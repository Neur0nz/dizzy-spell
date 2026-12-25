//! Making a search: from words or a query to the handle that answers for it.

use crate::handle::{Memo, Pinned, Scope};
use crate::rows::{EXTENSIONS, TYPES};
use crate::{
    content, fold_name, parse, pattern, users, Activity, AttrSet, ContentGuard, Engine, Fold,
    Handle, Owner, ParseError, Query, TextSource,
};
use index_core::{
    needle_part, without_direction_controls, Attr, QueryError, Snapshot, SortKey, TinyView,
};
use oskit::{lock, now};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Files `Engine::files_beneath` gives between two looks whether to make way.
const FILES_AT_ONCE: usize = 4096;

/// How long after a search it still makes way, and how often it looks: a letter typed brings
/// several, a little apart.
const MAKE_WAY: Duration = Duration::from_millis(20);

/// How long it makes way in all: searches that never end must not hold it up for good.
pub(crate) const MAKE_WAY_AT_MOST: Duration = Duration::from_secs(2);

/// The order of results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    /// Full path order: folder by folder, each folder's children by name.
    Path,
    Size,
    Modified,
    /// Creation time; an unknown one comes first. Needs an index that keeps it.
    Created,
    /// Last access time. Needs an index that keeps it.
    Accessed,
    /// The owner's user ID, not the name. Needs an index that keeps it.
    Owner,
    /// What the row's type is called (`Row::type_label`), ignoring ASCII case.
    Type,
    /// The extension; folders and files without one come first.
    Extension,
    /// The flags in `Row::flags`: rows with none first, then hidden, read-only, both, and the
    /// system's. Needs an index that keeps them.
    Marks,
}

impl SortBy {
    /// The core's key for this order.
    pub(crate) fn key(self) -> SortKey {
        match self {
            SortBy::Name => SortKey::Name,
            SortBy::Path => SortKey::Tree,
            SortBy::Size => SortKey::Attr(Attr::Size),
            SortBy::Modified => SortKey::Attr(Attr::Modified),
            SortBy::Created => SortKey::Attr(Attr::Created),
            SortBy::Accessed => SortKey::Attr(Attr::Accessed),
            SortBy::Owner => SortKey::Attr(Attr::Owner),
            SortBy::Type => SortKey::Label(&TYPES),
            SortBy::Extension => SortKey::Label(&EXTENSIONS),
            SortBy::Marks => SortKey::Flags,
        }
    }

    /// The optional attribute an index must keep to sort by this; empty for most.
    pub fn needs(self) -> AttrSet {
        self.key().needs()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

/// Why a query is not answered: it filters or sorts by an attribute the index does not keep,
/// it names folders (`docs/report`) and the index is the tiny profile's, which cannot answer
/// that, or it searches inside files (`content:`) and nothing reads files' text here
/// (`Engine::set_text_source`). Matching nothing would look like a bug, so the reason is named
/// instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotIndexed {
    /// The first attribute missing, alone.
    Attribute(AttrSet),
    /// Folder words, in the tiny profile.
    Folders,
    /// `content:` without a text source.
    NoReader,
}

impl std::fmt::Display for NotIndexed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            NotIndexed::Attribute(a) => QueryError::NotIndexed(a).fmt(f),
            NotIndexed::Folders => QueryError::NoFolderSet.fmt(f),
            NotIndexed::NoReader => f.write_str("searching inside files is not available here"),
        }
    }
}

impl std::error::Error for NotIndexed {}

/// Why a query that parses has no answer (`Handle::try_rows`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unanswered {
    /// The index lacks what the query asks about.
    NotIndexed(NotIndexed),
    /// A `path:` pattern is too large to test.
    TooLarge(ParseError),
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unanswered::NotIndexed(e) => e.fmt(f),
            Unanswered::TooLarge(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Unanswered {}

impl Engine {
    /// The tiny profile's index, as last opened: searches read it while no index is in memory
    /// (`pinned`), and it stays when one is installed.
    pub(crate) fn tiny(&self) -> Option<Arc<TinyView>> {
        lock(&self.shared.tiny).clone()
    }

    pub(crate) fn pin(&self) -> Option<Arc<Snapshot>> {
        lock(&self.shared.index).as_ref().map(|i| i.reader.pin())
    }

    /// What a search made now reads.
    pub(crate) fn pinned(&self) -> Option<Pinned> {
        match self.pin() {
            Some(s) => Some(Pinned::Snap(s)),
            None => self.tiny().map(Pinned::Tiny),
        }
    }

    /// The optional attributes the index as it is now keeps: none where nothing is indexed.
    pub fn attrs(&self) -> AttrSet {
        self.pinned().map_or(AttrSet::EMPTY, |p| p.attrs())
    }

    /// Whether `h` reads the index as it is now, so that the same search made again would find
    /// the same: false once a change was published or another index installed since. Cheap; a
    /// client asks it when `generation()` moved, which a new status does too.
    pub fn is_current(&self, h: &Handle) -> bool {
        match (&h.snap, &self.pinned()) {
            (Some(Pinned::Snap(s)), Some(Pinned::Snap(now))) => Arc::ptr_eq(s, now),
            (Some(Pinned::Tiny(v)), Some(Pinned::Tiny(now))) => Arc::ptr_eq(v, now),
            (None, None) => true,
            _ => false,
        }
    }

    /// Parse `text` and pin the current index. Cheap; does not run the query.
    pub fn search(&self, text: &str, sort: Sort) -> Result<Handle, ParseError> {
        let q = parse(text, now())?;
        Ok(self.search_query(q, sort))
    }

    /// Whether accents count in searches. Off by default: "resume" finds "résumé", and so
    /// does "résumé". A query's own `accents:` or `noaccents:` wins over this.
    pub fn match_accents(&self) -> bool {
        self.shared.match_accents.load(Ordering::Relaxed)
    }

    /// Make accents count in later searches, or not. Not saved: the app keeps the choice.
    pub fn set_match_accents(&self, on: bool) {
        self.shared.match_accents.store(on, Ordering::Relaxed);
    }

    /// Name folders by the names the system shows for them too. Windows shows its own
    /// folders in the language of its display: `Downloads` is "הורדות" in Hebrew and
    /// "Загрузки" in Russian, though the folder on disk keeps its English name. With
    /// ("הורדות", "Downloads") here, `in:הורדות` finds what is beneath every folder named
    /// Downloads. Each pair is (the name shown, the name on disk); a pair whose two names
    /// fold alike adds nothing. Replaces the earlier list.
    pub fn set_shown_names(&self, names: Vec<(String, Vec<u8>)>) {
        *lock(&self.shared.shown_names) = names.into();
    }

    /// Install what reads files' text for `content:` searches, and the guard past which a
    /// scan asks before reading (`Handle::consent`); `None` removes it, and `content:` is then
    /// refused. Handles made before keep the source they started with.
    pub fn set_text_source(&self, source: Option<Arc<dyn TextSource>>, guard: ContentGuard) {
        *lock(&self.shared.text_source) = source.map(|s| (s, guard));
    }

    /// How many files a `content:` search for `q` would read, were it to read every one it may:
    /// those the rest of the query finds and the text source reads. `None` without a source.
    /// Counted by the core, so call it off the interface thread.
    pub fn files_to_read(&self, q: &Query) -> Option<u64> {
        let (source, _) = lock(&self.shared.text_source).clone()?;
        let mut names = q.clone();
        names.content.clear();
        let h = self.search_query(names, Sort::default());
        Some(h.files_with(source.extensions()))
    }

    pub(crate) fn text_source(&self) -> Option<Arc<dyn TextSource>> {
        lock(&self.shared.text_source)
            .as_ref()
            .map(|(s, _)| s.clone())
    }

    /// Whether an index tells of files in some folder (`known_files`).
    pub fn knows_files(&self) -> bool {
        self.text_source().is_some_and(|s| !s.recalls().is_empty())
    }

    /// Whether something reads files' text here, so that `content:` is answered.
    pub fn reads_files(&self) -> bool {
        lock(&self.shared.text_source).is_some()
    }

    /// A `content:` search: a handle that reads the text of what the rest of the query finds
    /// (`content::Scan`).
    fn content_search(&self, mut q: Query, sort: Sort) -> Handle {
        let words = std::mem::take(&mut q.content);
        let names = Arc::new(self.search_query(q.clone(), sort));
        q.content = words;
        let mut h = Handle::over(&names, q, self.shared.searched.clone());
        let source = lock(&self.shared.text_source).clone();
        match source {
            _ if h.refused.is_some() => {}
            None => h.refused = Some(NotIndexed::NoReader),
            Some((source, guard)) => {
                h.content = Some(content::Scan::start(
                    names,
                    &h.q.content,
                    h.fold,
                    source,
                    guard,
                    self.shared.content_memory.clone(),
                ))
            }
        }
        h
    }

    /// The other names each of `words` stands for, by its place (`set_shown_names`). A
    /// shown name and the name on disk are one name: each stands for the other, and for
    /// every name linked to either by another pair, so that two words of a chain stand for
    /// the same names or for none in common, as the chain's matching needs
    /// (`index_core::within`). So `in:הורדות` also takes Downloads, and `in:downloads` also
    /// takes a folder really named הורדות.
    fn on_disk_names(&self, words: &[Vec<u8>], fold: Fold) -> Vec<(usize, Vec<u8>)> {
        let shown = lock(&self.shared.shown_names).clone();
        if shown.is_empty() {
            return Vec::new();
        }
        let folded: Vec<(Vec<u8>, Vec<u8>)> = shown
            .iter()
            .map(|(name, disk)| {
                let key = |n: &[u8]| fold_name(&without_direction_controls(n), fold);
                (key(name.as_bytes()), key(disk))
            })
            .collect();
        let mut out: Vec<(usize, Vec<u8>)> = Vec::new();
        for (i, w) in words.iter().enumerate() {
            // The word's class: every name linked to it, pair by pair, until none is added.
            let mut class = vec![fold_name(&without_direction_controls(w), fold)];
            let mut grew = true;
            while grew {
                grew = false;
                for (a, b) in &folded {
                    match (class.contains(a), class.contains(b)) {
                        (true, false) => class.push(b.clone()),
                        (false, true) => class.push(a.clone()),
                        _ => continue,
                    }
                    grew = true;
                }
            }
            out.extend(class.into_iter().skip(1).map(|n| (i, n)));
        }
        out
    }

    /// As `search`, for a query already parsed.
    pub fn search_query(&self, q: Query, sort: Sort) -> Handle {
        if !q.content.is_empty() {
            return self.content_search(q, sort);
        }
        self.shared.searched.touch();
        self.search_as(q, sort, self.shared.searched.clone())
    }

    /// Every file beneath `folder` with one of `exts`, in lower case, folder by folder: its path,
    /// size and modified time, until `take` says false. For work in the background: it makes way
    /// for searches, and is not taken for one, which would have the folders without a watch
    /// looked at five times as often (`ingest`'s `Run::poll_pace`).
    pub fn files_beneath(
        &self,
        folder: &Path,
        exts: &[&[u8]],
        take: &mut dyn FnMut(&Path, u64, i64) -> bool,
    ) {
        let q = Query {
            scope: Some(folder.to_path_buf()),
            ..Query::default()
        };
        let sort = Sort {
            by: SortBy::Path,
            descending: false,
        };
        let h = self.search_as(q, sort, Arc::new(Activity::new()));
        let Some(hits) = h.every_file_with(exts) else {
            return;
        };
        let (mut waited, mut on) = (Duration::ZERO, true);
        for at in (0..hits.len()).step_by(FILES_AT_ONCE) {
            while waited < MAKE_WAY_AT_MOST && self.shared.searched.busy(MAKE_WAY) {
                std::thread::sleep(MAKE_WAY);
                waited += MAKE_WAY;
            }
            let page = at..hits.len().min(at + FILES_AT_ONCE);
            h.files_at(&hits, page, &mut |_, path, size, modified| {
                on = take(path, size, modified);
                on
            });
            if !on {
                return;
            }
        }
    }

    /// `search_query` for names alone, which tells `activity` of its calls.
    pub(crate) fn search_as(&self, mut q: Query, sort: Sort, activity: Arc<Activity>) -> Handle {
        self.check_pages();
        let fold = if q.accents.unwrap_or_else(|| self.match_accents()) {
            Fold::Case
        } else {
            Fold::Bare
        };
        // A word of combining accents alone is nothing once accents are ignored.
        q.terms.retain(|t| !fold_name(t, fold).is_empty());
        q.excluded.retain(|t| !fold_name(t, fold).is_empty());
        for chain in &mut q.chains {
            chain.retain(|t| !fold_name(t, fold).is_empty());
        }
        q.chains.retain(|c| !c.is_empty());
        if let Some(names) = &mut q.scope_names {
            names.retain(|t| !fold_name(t, fold).is_empty());
        }
        let snap = self.pinned();
        let refused = snap.as_ref().and_then(|s| {
            let missing = q.needs().union(sort.by.needs()).without(s.attrs());
            if !missing.is_empty() {
                return Some(NotIndexed::Attribute(missing.first()));
            }
            // The tiny profile keeps no folder names in memory to build a folder set from.
            let folders = q.names_folders() || q.patterns.iter().any(|p| p.path);
            (matches!(s, Pinned::Tiny(_)) && folders).then_some(NotIndexed::Folders)
        });
        // Whether the query can be told here to match nothing, whatever its folder is.
        let mut nowhere = false;
        let owner = match &q.owner {
            None => None,
            Some(Owner::Id(id)) => Some(*id),
            Some(Owner::Name(_)) if refused.is_some() => None,
            Some(Owner::Name(name)) => {
                let id = users::id_of(name);
                if id.is_none() {
                    // A user no one is named: nothing matches, as in a folder that does not
                    // exist.
                    nowhere = true;
                }
                id
            }
        };
        // Patterns are tested on each name, after the scan has found those holding their
        // words. `parse` has built each for both folds, so this does not fail; were it to,
        // the query would find nothing. What tests the paths of a `path:` pattern can take
        // long to build, so the first read does (`Handle::path_patterns`).
        let patterns = pattern::Patterns::new(&q.patterns, &q.any_of, fold).unwrap_or_else(|_| {
            nowhere = true;
            pattern::Patterns {
                matches: None,
                words: Vec::new(),
                any_words: Vec::new(),
            }
        });
        let terms: Vec<Vec<u8>> = q.terms.iter().chain(&patterns.words).cloned().collect();
        // The core scans for one word: the longest, cut to what the scan accepts. It tests the
        // rest, and that word whole when it was cut, on each name the scan finds.
        let longest = terms
            .iter()
            .enumerate()
            .max_by_key(|(_, t)| t.len())
            .map(|(i, _)| i);
        let primary = longest.map(|i| needle_part(&terms[i], fold).to_vec());
        let also = terms
            .iter()
            .enumerate()
            .filter(|&(i, t)| {
                Some(i) != longest || primary.as_ref().is_some_and(|p| p.len() < t.len())
            })
            .map(|(_, t)| t.clone())
            .collect();
        let scope_also = q
            .scope_names
            .as_ref()
            .map(|n| self.on_disk_names(n, fold))
            .unwrap_or_default();
        Handle {
            snap,
            q,
            scope_also,
            primary,
            also,
            matches: patterns.matches,
            any_words: patterns.any_words,
            owner,
            sort,
            refused,
            fold,
            activity,
            watch: Arc::default(),
            count_watch: Arc::default(),
            content: None,
            merge: false,
            memo: Memo {
                scope: match nowhere {
                    true => Scope::Nothing.into(),
                    false => OnceLock::new(),
                },
                ..Memo::default()
            },
        }
    }
}

/// Folder names as the system shows them, each with the folder's name on disk.
pub(crate) type ShownNames = Arc<[(String, Vec<u8>)]>;
