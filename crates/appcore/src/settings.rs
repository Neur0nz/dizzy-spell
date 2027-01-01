//! The settings screen's model: the indexing rules as a draft until Apply, the engine's
//! answers about them, and where the page is scrolled. The screen itself is the window's
//! (`crates/ui/src/settings.rs`).
//!
//! Changes are a draft until Apply, because applying re-reads the folders (all but a new share
//! rescan interval, which is only saved). Search keeps answering from the current index
//! meanwhile.

use std::path::PathBuf;

use crate::columns::Column;
use crate::group;
use crate::places;
use engine::admin::NotDone;
use engine::{
    HardDriveNeed, IndexMemory, JournalReach, MemorySettings, SettingsProblem, Status, Storage,
    WatchRoom,
};

/// What the index keeps and leaves out: the engine's settings, which it saves and re-indexes
/// for when they change.
pub type Rules = engine::IndexSettings;
use engine::Attributes as Attrs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attr {
    Created,
    Accessed,
    Flags,
    Owner,
}

impl Attr {
    pub const ALL: [Attr; 4] = [Attr::Created, Attr::Accessed, Attr::Flags, Attr::Owner];

    pub fn name(self) -> &'static str {
        match self {
            Attr::Created => "Created date",
            Attr::Accessed => "Last opened date",
            Attr::Flags => "Hidden, read-only and system marks",
            Attr::Owner => "Owner",
        }
    }

    /// What it lets you do, then what it costs.
    pub fn note(self) -> String {
        format!("{} About {}.", self.what(), self.cost("entries"))
    }

    /// What the Columns menu says before it indexes one: the same, and that it takes a walk.
    pub fn ask(self) -> String {
        let (what, cost) = (self.what(), self.cost("entries"));
        format!("{what} About {cost}, and one new pass over your folders.")
    }

    fn what(self) -> &'static str {
        match self {
            Attr::Created => "Filter and sort by when a file was made.",
            Attr::Accessed => {
                "Filter and sort by when a file was last opened. It refreshes when its folder is read again, not on every open."
            }
            Attr::Flags => "Filter and sort by marks: hidden, read-only and system.",
            Attr::Owner => "Filter and sort by who owns a file.",
        }
    }

    /// The memory it takes: "8 MB per million", and of what (`entries`) where there is room.
    pub fn cost(self, entries: &str) -> String {
        let mb = match self {
            Attr::Created | Attr::Accessed => 8,
            Attr::Owner => 4,
            Attr::Flags => 1,
        };
        format!("{mb} MB per million {entries}").trim_end().into()
    }

    /// The attribute that `column` shows, of those the index keeps only when asked.
    pub fn of(column: Column) -> Option<Attr> {
        match column {
            Column::Created => Some(Attr::Created),
            Column::Opened => Some(Attr::Accessed),
            Column::Owner => Some(Attr::Owner),
            Column::Marks => Some(Attr::Flags),
            _ => None,
        }
    }

    /// Whether this platform indexes it.
    pub fn indexed_here(self) -> bool {
        self != Attr::Owner || Attrs::OWNER_INDEXED
    }
}

pub trait AttrsExt {
    fn get(&self, a: Attr) -> bool;
    fn set(&mut self, a: Attr, on: bool);
}

impl AttrsExt for Attrs {
    fn get(&self, a: Attr) -> bool {
        match a {
            Attr::Created => self.created,
            Attr::Accessed => self.accessed,
            Attr::Flags => self.flags,
            Attr::Owner => self.owner,
        }
    }

    fn set(&mut self, a: Attr, on: bool) {
        match a {
            Attr::Created => self.created = on,
            Attr::Accessed => self.accessed = on,
            Attr::Flags => self.flags = on,
            Attr::Owner => self.owner = on,
        }
    }
}

/// How many separate changes `self` makes to `from`: each switch, and each name or folder
/// added or removed.
pub fn changes_between(draft: &Rules, from: &Rules) -> usize {
    let flips = [
        draft.skip_system != from.skip_system,
        draft.skip_hidden != from.skip_hidden,
        draft.show_unreadable != from.show_unreadable,
        draft.background.low_priority != from.background.low_priority,
        draft.background.wait_for_idle != from.background.wait_for_idle,
        draft.share_rescan_hours != from.share_rescan_hours,
        draft.own_smb_client != from.own_smb_client,
        draft.admin_access != from.admin_access,
        draft.share_listings != from.share_listings,
    ]
    .into_iter()
    .chain(Attr::ALL.map(|a| draft.attributes.get(a) != from.attributes.get(a)))
    .filter(|&b| b)
    .count();
    fn diff<T: PartialEq>(a: &[T], b: &[T]) -> usize {
        a.iter().filter(|x| !b.contains(x)).count() + b.iter().filter(|x| !a.contains(x)).count()
    }
    flips + diff(&draft.skip_names, &from.skip_names) + diff(&draft.places, &from.places)
}

/// An Apply: the engine saving the settings, then the re-index for them.
#[derive(Debug, Clone, PartialEq)]
pub struct Applying {
    /// Entries in the index before it, for "of about N".
    pub before: u64,
    /// What the engine had before, put back if it refuses.
    pub previous: Rules,
    /// Whether the settings change, so that the engine walks again for them. Applying the
    /// same settings only rewrites a file that could not be read.
    pub rewalk: bool,
    /// Whether the engine has taken them. Until then, what it says is about the index as it
    /// was.
    pub saved: bool,
}

/// Said when the engine took the settings but is not following changes, so it does not walk
/// again now (`Status::ReadOnly` or `Status::Failed`).
pub const SAVED_FOR_LATER: &str =
    "Saved. Not following changes now, so they take effect when this copy next indexes.";

#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// What the engine has now.
    pub current: Rules,
    /// What the screen shows; Apply sends it.
    pub draft: Rules,
    pub name_field: String,
    /// The network shares there are, as read when the screen opened (`Engine::shares`); `None`
    /// until then.
    pub shares: Option<Vec<engine::Share>>,
    /// Why the last name or folder was refused.
    pub problem: Option<String>,
    /// Why the engine refused the last Apply, until the next Apply or Discard.
    pub refused: Option<String>,
    pub applying: Option<Applying>,
    /// Said once an Apply is done (re-indexed, or only saved), until the next change.
    pub done: Option<String>,
    /// The summon hotkey as being typed.
    pub hotkey_field: String,
    /// What keeps the engine from using the settings as they are, as it last said.
    pub engine_problem: Option<SettingsProblem>,
    /// What the last full walk left out, per rule.
    pub report: Option<engine::WalkReport>,
    /// Heap bytes the index holds, by part, as last read (`Engine::index_memory`).
    pub index_memory: Option<IndexMemory>,
    /// Bytes the saved index takes on disk (`Engine::index_disk_use`), `None` inside for one
    /// that is not saved; `None` until read.
    pub index_disk: Option<Option<u64>>,
    /// Bytes the whole app holds in RAM, as last read (`usage::app_memory`).
    pub app_memory: Option<u64>,
    /// What the index needs of the limit when it is saved on a hard drive, as last read
    /// (`Engine::hard_drive_need`); `None` elsewhere.
    pub hard_drive: Option<HardDriveNeed>,
    /// The folders kept ready to search inside; `None` in a run that keeps none. Changes apply
    /// at once, outside the draft.
    pub inside: Option<crate::inside::Page>,
    /// The memory limit and profile, as last chosen or as the engine last said. Applied at
    /// once, outside the draft: they never re-index.
    pub memory: MemorySettings,
    /// Why the engine refused the last memory choice, or could not read the saved one.
    pub memory_problem: Option<String>,
    /// The profile the index is laid out by now (`Engine::profile_in_use`). A new choice
    /// waits for the next start, and the screen says so while the two differ.
    pub in_use: Option<Storage>,
    /// Where the index is kept, as last read (`Engine::index_folder`).
    pub index_folder: Option<engine::IndexFolder>,
    /// Why the engine refused the last folder chosen for the index.
    pub index_folder_problem: Option<String>,
    /// Whether "Reset settings" was pressed and waits for a yes.
    pub confirm_reset: bool,
    /// Whether the settings were reset since the page opened.
    pub was_reset: bool,
    /// The rebuild of the index asked for on this page.
    pub rebuild: Option<Rebuild>,
    /// The change journals of the drives indexed; none on a system without them.
    pub journals: Vec<JournalReach>,
    /// The larger journals asked for on this page, until they are there.
    pub lengthening: Option<Asking>,
    /// How far the limit on watched folders goes (Linux); `None` until read, and where there is
    /// none.
    pub watch_room: Option<WatchRoom>,
    /// The higher limit asked for on this page.
    pub raising: Option<Asking>,
    /// Why a folder could not be opened from the page.
    pub folder_problem: Option<String>,
    /// Where the page is scrolled to, for the section list.
    pub nav: Nav,
}

/// A rebuild of the index the person asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum Rebuild {
    Running,
    /// With this many entries.
    Done(u64),
    Failed(String),
}

/// The person asked for something that takes an administrator.
#[derive(Debug, Clone, PartialEq)]
pub enum Asking {
    /// The system asks them, or is at it.
    Running,
    /// They said no.
    Declined,
    Failed(String),
    /// Said only where the page does not show it by itself.
    Done,
}

impl From<NotDone> for Asking {
    fn from(no: NotDone) -> Asking {
        match no {
            NotDone::Declined => Asking::Declined,
            NotDone::Failed(why) => Asking::Failed(why),
        }
    }
}

/// A change to the draft, or what is done with it.
#[derive(Debug, Clone)]
pub enum Edit {
    SkipSystem(bool),
    SkipHidden(bool),
    NameField(String),
    AddName,
    RemoveName(usize),
    /// Mark place `i` Index (true) or Leave out.
    PlaceIndex(usize, bool),
    RemovePlace(usize),
    /// Mark these folders, picked in the system's folder picker, Index (true) or Leave out.
    Picked(bool, Vec<PathBuf>),
    /// Index all of a share, or none of it.
    IndexShare(PathBuf),
    StopShare(PathBuf),
    ShowUnreadable(bool),
    Attr(Attr, bool),
    LowPriority(bool),
    WaitForIdle(bool),
    /// Hours between share rescans, 0 for never.
    ShareRescan(u32),
    /// List Windows shares with Dizzy's own SMB client, or with Windows' own.
    OwnSmbClient(bool),
    ShareListings(bool),
    /// Read drives' own tables of their files when the index is rebuilt or a drive is added,
    /// with administrator rights that Windows asks for.
    AdminAccess(bool),
    HotkeyField(String),
    Defaults,
    Discard,
    Apply,
}

/// What happens on the page itself: nothing about the settings, so nothing said about them goes.
#[derive(Debug, Clone)]
pub enum Page {
    /// Scroll to a section.
    Jump(Section),
    /// A section's height as laid out, for where the next one starts.
    Measured(Section, f32),
    /// The page scrolled: its offset, and the furthest it scrolls.
    Scrolled(f32, f32),
    /// A folder opened, or why not.
    FolderOpened(Result<(), String>),
    /// The index is built again, with this many entries, or why not.
    Rebuilt(Result<u64, String>),
    /// How far back the drives' change journals reach.
    Journals(Vec<JournalReach>),
    /// They were made larger or not, and how far they reach now.
    Lengthened(Result<(), NotDone>, Vec<JournalReach>),
    /// How far the limit on watched folders goes.
    WatchRoom(Option<WatchRoom>),
    /// It was raised or not, and how far it goes now.
    Raised(Result<(), NotDone>, Option<WatchRoom>),
    /// Ask before resetting (true), or never mind.
    ConfirmReset(bool),
}

/// A folder of the app's own that the page can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    Settings,
    Logs,
}

impl Settings {
    pub fn new(current: Rules) -> Settings {
        Settings {
            draft: current.clone(),
            current,
            ..Settings::default()
        }
    }

    /// The network shares read so far, none until they were (`shares`).
    pub fn shares(&self) -> &[engine::Share] {
        self.shares.as_deref().unwrap_or_default()
    }

    pub fn changes(&self) -> usize {
        changes_between(&self.draft, &self.current)
    }

    /// Whether the engine's problem is one Apply answers, even with no change: rewriting an
    /// unreadable file, or building the index again for new attributes.
    pub fn needs_apply(&self) -> bool {
        matches!(
            self.engine_problem,
            Some(SettingsProblem::Unreadable(_) | SettingsProblem::NotApplied(_))
        )
    }

    /// Whether applying the draft walks the folders again: not when only the share rescan
    /// interval changes.
    pub fn rewalks(&self) -> bool {
        !self.draft.same_walk(&self.current)
    }

    /// Take what happened on the page. Returns the offset to scroll it to, if it is to scroll.
    pub fn page(&mut self, msg: Page) -> Option<f32> {
        match msg {
            Page::Jump(s) => return self.nav.jump(s),
            Page::Measured(s, h) => return self.nav.measured(s, h),
            Page::Scrolled(offset, max) => self.nav.scrolled(offset, max),
            Page::FolderOpened(answer) => self.folder_problem = answer.err(),
            Page::Rebuilt(answer) => {
                self.rebuild = Some(match answer {
                    Ok(entries) => Rebuild::Done(entries),
                    Err(why) => Rebuild::Failed(why),
                })
            }
            Page::Journals(now) => self.journals = now,
            Page::Lengthened(answer, now) => {
                self.journals = now;
                self.lengthening = answer.err().map(Asking::from);
            }
            Page::WatchRoom(now) => self.watch_room = now,
            Page::Raised(answer, now) => {
                self.watch_room = now;
                self.raising = Some(answer.map_or_else(Asking::from, |()| Asking::Done));
            }
            Page::ConfirmReset(ask) => {
                self.confirm_reset = ask;
                self.was_reset = false;
            }
        }
        None
    }

    /// Change the draft. Returns the rules to send to the engine on Apply.
    pub fn update(&mut self, msg: Edit, entries: u64) -> Option<Rules> {
        self.problem = None;
        let d = &mut self.draft;
        // The places as they were, kept back for a change that would leave none marked Index.
        let edits_places = matches!(
            msg,
            Edit::PlaceIndex(..)
                | Edit::RemovePlace(_)
                | Edit::Picked(..)
                | Edit::IndexShare(_)
                | Edit::StopShare(_)
        );
        let places_before =
            (edits_places && d.places.iter().any(|p| p.index)).then(|| d.places.clone());
        match msg {
            Edit::SkipSystem(on) => d.skip_system = on,
            Edit::SkipHidden(on) => d.skip_hidden = on,
            Edit::NameField(s) => {
                self.name_field = s;
                return None;
            }
            Edit::AddName => {
                let name = self.name_field.trim().to_string();
                match check_name(&name) {
                    Err(why) => self.problem = Some(why.into()),
                    Ok(()) if d.skip_names.iter().any(|n| same_name(n, &name)) => {
                        self.problem = Some(format!("{name} is already left out."))
                    }
                    Ok(()) => {
                        d.skip_names.push(name);
                        self.name_field.clear();
                    }
                }
            }
            Edit::RemoveName(i) => {
                if i < d.skip_names.len() {
                    d.skip_names.remove(i);
                }
            }
            Edit::HotkeyField(s) => {
                self.hotkey_field = s;
                return None;
            }
            Edit::PlaceIndex(i, on) => {
                if let Some(p) = d.places.get_mut(i) {
                    p.index = on;
                }
            }
            Edit::RemovePlace(i) => {
                if i < d.places.len() {
                    d.places.remove(i);
                }
            }
            Edit::Picked(index, picked) => {
                if picked.is_empty() {
                    return None;
                }
                for p in picked {
                    // The engine walks the place marked Index that holds the others: one
                    // outside every place is a new folder to walk.
                    if index && !d.places.iter().any(|q| q.index && p.starts_with(&q.path)) {
                        d.places.retain(|q| !(q.index && q.path.starts_with(&p)));
                        d.places.push(engine::Place::index(p));
                    } else {
                        places::set(
                            &mut d.places,
                            self.shares.as_deref().unwrap_or_default(),
                            &p,
                            index,
                        );
                    }
                }
            }
            Edit::IndexShare(p) => places::index_share(&mut d.places, &p),
            Edit::StopShare(p) => places::stop_share(&mut d.places, &p),
            Edit::ShowUnreadable(on) => d.show_unreadable = on,
            // Named in full: `Attributes::set` is the set the index keeps.
            Edit::Attr(a, on) => AttrsExt::set(&mut d.attributes, a, on),
            Edit::LowPriority(on) => d.background.low_priority = on,
            Edit::WaitForIdle(on) => d.background.wait_for_idle = on,
            Edit::ShareRescan(h) => d.share_rescan_hours = h,
            Edit::OwnSmbClient(on) => d.own_smb_client = on,
            Edit::ShareListings(on) => d.share_listings = on,
            Edit::AdminAccess(on) => d.admin_access = on,
            // The folders stay: defaults are about what is left out by rule, not where.
            Edit::Defaults => {
                let places = std::mem::take(&mut d.places);
                *d = Rules {
                    places,
                    ..Rules::default()
                };
            }
            Edit::Discard => {
                *d = self.current.clone();
                self.name_field.clear();
                self.refused = None;
            }
            Edit::Apply => {
                let n = self.changes();
                // With no change, Apply only answers the engine's problem: it rewrites a file
                // that could not be read, or builds the index again for new attributes.
                if self.applying.is_some() || (n == 0 && !self.needs_apply()) {
                    return None;
                }
                // Never saved with no folder marked Index: the engine would have nothing chosen
                // to walk. The changes below keep one; settings that had none to begin with
                // (the window started on folders named on the command line, with settings
                // from before places) are applied once one is chosen.
                if !self.draft.places.iter().any(|p| p.index) {
                    self.problem = Some(LAST_PLACE.into());
                    return None;
                }
                let rewalk = self.rewalks()
                    || matches!(self.engine_problem, Some(SettingsProblem::NotApplied(_)));
                let previous = std::mem::replace(&mut self.current, self.draft.clone());
                self.applying = Some(Applying {
                    before: entries,
                    previous,
                    rewalk,
                    saved: false,
                });
                self.refused = None;
                self.done = None;
                self.confirm_reset = false;
                return Some(self.current.clone());
            }
        }
        if let Some(before) = places_before {
            if !self.draft.places.iter().any(|p| p.index) {
                self.draft.places = before;
                self.problem = Some(LAST_PLACE.into());
            }
        }
        self.done = None;
        None
    }

    /// Keep `attr` in the index from now on, asked for outside the page: only that changes, and
    /// what else is in the draft waits there for Apply. `now` is what the engine has, which
    /// another window may have changed since this one looked, and `problem` what keeps it from
    /// using that. Returns the rules to send, answered as Apply's are (`applied`).
    ///
    /// Asked while the index is built for an earlier change, the engine builds it once more
    /// after; not before it has saved that one, whose answer would be taken for this one's.
    pub fn index(
        &mut self,
        attr: Attr,
        now: Rules,
        problem: Option<&SettingsProblem>,
        entries: u64,
    ) -> Option<Rules> {
        // The same rules again try again.
        let failed = matches!(problem, Some(SettingsProblem::NotApplied(_)));
        if self.saving() || (now.attributes.get(attr) && !failed) {
            return None;
        }
        let mut rules = now.clone();
        AttrsExt::set(&mut rules.attributes, attr, true);
        self.rebase(now.clone());
        AttrsExt::set(&mut self.draft.attributes, attr, true);
        self.refused = match problem {
            // Saving would replace the file with settings nobody was shown.
            Some(SettingsProblem::Unreadable(_)) => Some(UNREADABLE.into()),
            _ if !rules.places.iter().any(|p| p.index) => Some(LAST_PLACE.into()),
            _ => None,
        };
        if self.refused.is_some() {
            return None;
        }
        self.current = rules.clone();
        self.applying = Some(Applying {
            before: entries,
            previous: now,
            rewalk: true,
            saved: false,
        });
        self.done = None;
        Some(rules)
    }

    /// Whether the engine has yet to answer the last rules sent to it.
    pub fn saving(&self) -> bool {
        self.applying.as_ref().is_some_and(|a| !a.saved)
    }

    /// Why the engine did not take `attr`, when it was the last to be asked for.
    pub fn refused_for(&self, attr: Attr) -> Option<&str> {
        let asked = self.draft.attributes.get(attr) && !self.current.attributes.get(attr);
        self.refused.as_deref().filter(|_| asked)
    }

    /// Put the draft's changes on top of what the engine has `now`, which another window may
    /// have changed since this one looked: its Columns menu turns attributes on, and applying
    /// the draft as it was would turn them off again. Not while the engine has yet to take what
    /// this window sent.
    pub fn rebase(&mut self, now: Rules) {
        if self.saving() {
            return;
        }
        fn take<T: PartialEq + Clone>(draft: &mut T, was: &T, now: &T) {
            if draft == was {
                draft.clone_from(now);
            }
        }
        let (d, was) = (&mut self.draft, &self.current);
        // Named each, so that a setting added later is not forgotten here.
        let Rules {
            skip_names,
            places,
            skip_system,
            skip_hidden,
            show_unreadable,
            attributes,
            share_rescan_hours,
            background,
            own_smb_client,
            admin_access,
            share_listings,
            before_places,
        } = &now;
        take(&mut d.skip_names, &was.skip_names, skip_names);
        take(&mut d.places, &was.places, places);
        take(&mut d.skip_system, &was.skip_system, skip_system);
        take(&mut d.skip_hidden, &was.skip_hidden, skip_hidden);
        take(
            &mut d.show_unreadable,
            &was.show_unreadable,
            show_unreadable,
        );
        for a in Attr::ALL {
            if d.attributes.get(a) == was.attributes.get(a) {
                AttrsExt::set(&mut d.attributes, a, attributes.get(a));
            }
        }
        take(
            &mut d.share_rescan_hours,
            &was.share_rescan_hours,
            share_rescan_hours,
        );
        take(&mut d.background, &was.background, background);
        take(&mut d.own_smb_client, &was.own_smb_client, own_smb_client);
        take(&mut d.admin_access, &was.admin_access, admin_access);
        take(&mut d.share_listings, &was.share_listings, share_listings);
        take(&mut d.before_places, &was.before_places, before_places);
        self.current = now;
    }

    /// The engine's answer to Apply, with its status and `Engine::follows_settings` as of
    /// that answer.
    pub fn applied(&mut self, answer: Result<(), String>, status: &Status, follows: bool) {
        let Some(a) = &mut self.applying else {
            return;
        };
        match answer {
            Err(why) => {
                // Nothing changed in the engine: its settings back, the draft kept, and why.
                self.current = a.previous.clone();
                self.applying = None;
                self.refused = Some(format!("Not applied: {why}"));
            }
            Ok(()) if !a.rewalk => {
                self.applying = None;
                self.done = Some("Settings saved.".into());
            }
            // Not following changes: nothing walks again now.
            Ok(()) if matches!(status, Status::ReadOnly(_) | Status::Failed(_)) => {
                self.applying = None;
                self.done = Some(SAVED_FOR_LATER.into());
            }
            Ok(()) => {
                a.saved = true;
                // The walk may be over already, with no change of status left to say so.
                self.follow(status, follows);
            }
        }
    }

    /// Follow the engine while a re-index runs; say once it is done. `follows` is
    /// `Engine::follows_settings`: the index was walked with the settings in use.
    pub fn follow(&mut self, status: &Status, follows: bool) {
        let Some(a) = &self.applying else {
            return;
        };
        if !a.saved {
            return;
        }
        match status {
            Status::Ready { entries, .. } if follows => {
                let change = match a.before.cmp(entries) {
                    _ if a.before == 0 => String::new(),
                    std::cmp::Ordering::Greater => format!(", {} fewer", group(a.before - entries)),
                    std::cmp::Ordering::Less => format!(", {} more", group(entries - a.before)),
                    std::cmp::Ordering::Equal => String::new(),
                };
                self.applying = None;
                self.done = Some(match entries {
                    0 => "Re-indexed. Nothing is in the folders chosen.".into(),
                    &n => format!("Re-indexed. {}{change}.", crate::status::entries_words(n)),
                });
            }
            Status::Failed(why) => {
                self.applying = None;
                self.done = Some(format!("Re-indexing stopped: {why}"));
            }
            _ => {}
        }
    }
}

/// Said when a change would leave no folder marked Index.
const LAST_PLACE: &str = "Index at least one folder: with none, there is nothing to search.";

/// Said when an attribute is asked for outside the page and the saved settings cannot be read.
const UNREADABLE: &str =
    "The indexing settings could not be read. Settings says why, and can save them anew.";

/// Whether two names to leave out are the same rule: without case where the walk matches
/// names without case (Windows and macOS).
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// A name to leave out: one name, not a path, optionally with `*` and `?`.
fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        Err("Type a name, such as node_modules or *.tmp.")
    } else if name.contains('/') || name.contains('\\') {
        Err("A name cannot hold / or \\. To leave out one folder, add it under Folders.")
    } else if name == "*" || name == "." || name == ".." {
        Err("That would leave out everything.")
    } else {
        Ok(())
    }
}

/// The page's sections, in order: their headings, and the list down the left that jumps to
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Summon,
    Look,
    Search,
    Folders,
    Inside,
    LeaveOut,
    Unreadable,
    AlsoIndex,
    Background,
    Memory,
    Troubleshooting,
    About,
}

impl Section {
    pub const ALL: [Section; 12] = [
        Section::Summon,
        Section::Look,
        Section::Search,
        Section::Folders,
        Section::Inside,
        Section::LeaveOut,
        Section::Unreadable,
        Section::AlsoIndex,
        Section::Background,
        Section::Memory,
        Section::Troubleshooting,
        Section::About,
    ];

    /// The page's last section.
    const LAST: Section = Section::ALL[Section::ALL.len() - 1];

    pub fn title(self) -> &'static str {
        match self {
            Section::Summon => "Shortcut and startup",
            Section::Look => "Appearance",
            Section::Search => "Search",
            Section::LeaveOut => "Leave out",
            Section::Unreadable => "Locked folders",
            Section::AlsoIndex => "Extra details",
            Section::Folders => "Folders",
            Section::Inside => "Inside files",
            Section::Background => "Background work",
            Section::Memory => "Memory",
            Section::Troubleshooting => "Troubleshooting",
            Section::About => "About",
        }
    }

    /// The first section of the advanced group, which the page and its list set apart:
    /// settings most people never need. It ends before `About`.
    pub const ADVANCED: Section = Section::AlsoIndex;

    /// Whether the page has this section: Android has no summon window or hotkey, and no
    /// search inside files.
    pub fn on_page(self) -> bool {
        !(cfg!(target_os = "android") && matches!(self, Section::Summon | Section::Inside))
    }
}

/// Where the page is scrolled to, and where each section starts on it: each section reports
/// its height as it is laid out (a `sensor`), and the page's scrollable reports its offset.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Nav {
    /// Each section's height, by `Section as usize`, as last laid out.
    heights: [f32; Section::ALL.len()],
    /// Which sections have reported a height since the page was opened.
    measured: [bool; Section::ALL.len()],
    /// A jump asked for before the sections above its heading were laid out (the page opened
    /// at a section): made once they have reported, since until then every section starts
    /// at 0.
    pending: Option<Section>,
    /// How far the page is scrolled, and the furthest it can be.
    offset: f32,
    max: f32,
    /// The section last jumped to, and its heading's offset (the page stops short of it at
    /// its end): it stays the one marked while the page is there, even when the page could
    /// not bring its heading up to the top (a short section at the end).
    jumped: Option<(Section, f32)>,
}

impl Nav {
    /// Where `s`'s heading block starts on the page.
    pub fn top(&self, s: Section) -> f32 {
        self.heights[..s as usize].iter().sum()
    }

    /// The section being read: the one jumped to while the page stays there, else the last
    /// one whose start has scrolled up to the top, or the last one once the page is at its
    /// end.
    pub fn current(&self) -> Section {
        // Half a pixel either way: offsets come back from layout as floats.
        const NEAR: f32 = 0.5;
        if let Some((s, top)) = self.jumped {
            // Where the jump landed: the page stops at its end, once it has said where that is.
            let at = if self.max > 0.0 {
                top.min(self.max)
            } else {
                top
            };
            if (self.offset - at).abs() <= NEAR {
                return s;
            }
        }
        if self.max > 0.0 && self.offset >= self.max - NEAR {
            return Section::LAST;
        }
        Section::ALL
            .into_iter()
            .rev()
            .find(|&s| self.top(s) <= self.offset + NEAR)
            .unwrap_or(Section::Summon)
    }

    /// Scroll to `s`: the offset to ask for, which the page clamps to its end. None while the
    /// page is not laid out down to `s` yet: the jump waits, and `measured` makes it.
    pub fn jump(&mut self, s: Section) -> Option<f32> {
        let laid_out = Section::ALL[..=s as usize]
            .iter()
            .all(|&above| !above.on_page() || self.measured[above as usize]);
        if !laid_out {
            self.pending = Some(s);
            return None;
        }
        self.pending = None;
        let top = self.top(s);
        self.jumped = Some((s, top));
        Some(top)
    }

    /// Record a section's height as laid out. Returns the offset of a waiting jump that can
    /// now be made.
    pub fn measured(&mut self, s: Section, height: f32) -> Option<f32> {
        self.heights[s as usize] = height;
        self.measured[s as usize] = true;
        self.pending.and_then(|p| self.jump(p))
    }

    /// Whether the page scrolled to `offset`, of `max`, would mark another section or has
    /// another end (its content or window changed size). A scroll step that does neither
    /// needs no `Scrolled`: the offset kept is then only as near as the last step that did.
    pub fn moves(&self, offset: f32, max: f32) -> bool {
        if max != self.max {
            return true;
        }
        let mut there = self.clone();
        there.scrolled(offset, max);
        there.current() != self.current()
    }

    fn scrolled(&mut self, offset: f32, max: f32) {
        self.offset = offset;
        self.max = max;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::Progress;

    /// The defaults with no attribute on, and with the one folder marked Index that settings
    /// always have.
    fn rules() -> Rules {
        Rules {
            places: vec![engine::Place::index("/h")],
            attributes: Attrs::NONE,
            ..Rules::default()
        }
    }

    /// Sections 100 px high each, on a page that scrolls `max`.
    fn nav(max: f32) -> Settings {
        let mut s = Settings::default();
        for sec in Section::ALL {
            s.page(Page::Measured(sec, 100.0));
        }
        s.page(Page::Scrolled(0.0, max));
        s
    }

    #[test]
    fn applying_nothing_says_nothing_even_with_no_folder_marked() {
        // Started on folders named on the command line: no places in the settings.
        let mut s = Settings::new(Rules::default());
        assert_eq!(s.update(Edit::Apply, 0), None);
        assert_eq!(s.problem, None);
        s.update(Edit::SkipHidden(!s.current.skip_hidden), 0);
        assert_eq!(s.update(Edit::Apply, 0), None);
        assert_eq!(s.problem.as_deref(), Some(LAST_PLACE));
    }

    fn with(rules: &Rules, attrs: &[Attr]) -> Rules {
        let mut rules = rules.clone();
        for &a in attrs {
            AttrsExt::set(&mut rules.attributes, a, true);
        }
        rules
    }

    const READY: Status = Status::Ready {
        entries: 12,
        unsaved: None,
    };

    #[test]
    fn an_attribute_asked_for_outside_the_page_leaves_the_draft_a_draft() {
        // The window never opened Settings: what it has is the defaults.
        let mut s = Settings::default();
        let sent = s.index(Attr::Created, rules(), None, 10);
        assert_eq!(sent, Some(with(&rules(), &[Attr::Created])));
        assert_eq!((s.changes(), s.saving()), (0, true));
        // The answer to the second would be taken for the first's.
        let now = sent.unwrap();
        assert_eq!(s.index(Attr::Owner, now.clone(), None, 10), None);
        // Once saved, one more can be asked for while the index is built for the first.
        s.applied(
            Ok(()),
            &Status::CatchingUp(Progress::listing(3, None)),
            false,
        );
        let sent = s.index(Attr::Owner, now, None, 10).unwrap();
        assert_eq!(sent, with(&rules(), &[Attr::Created, Attr::Owner]));
        s.applied(Ok(()), &READY, true);
        assert_eq!(s.applying, None);
        assert_eq!(s.done.as_deref(), Some("Re-indexed. 12 entries, 2 more."));
        assert_eq!(s.index(Attr::Owner, sent, None, 10), None, "it has it");

        // A change made on the page waits for its Apply.
        let mut s = Settings::new(rules());
        s.update(Edit::SkipHidden(!rules().skip_hidden), 0);
        let sent = s.index(Attr::Flags, rules(), None, 10).unwrap();
        assert_eq!(sent, with(&rules(), &[Attr::Flags]));
        assert_eq!(s.changes(), 1);
        assert_eq!(s.draft.skip_hidden, !rules().skip_hidden);
        assert!(s.draft.attributes.get(Attr::Flags));
    }

    #[test]
    fn an_attribute_refused_says_why_and_can_be_asked_for_again() {
        let mut s = Settings::default();
        let refused = |s: &Settings, a| s.refused_for(a).map(String::from);
        let nowhere = Rules {
            places: Vec::new(),
            ..rules()
        };
        assert_eq!(s.index(Attr::Created, nowhere, None, 0), None);
        assert_eq!(refused(&s, Attr::Created).as_deref(), Some(LAST_PLACE));
        assert_eq!(refused(&s, Attr::Owner), None);

        s.index(Attr::Created, rules(), None, 0).unwrap();
        assert_eq!(refused(&s, Attr::Created), None);
        s.applied(Err("the disk is full".into()), &READY, true);
        let why = refused(&s, Attr::Created);
        assert_eq!(why.as_deref(), Some("Not applied: the disk is full"));
        // The page says the same, over a change to apply.
        assert_eq!((s.changes(), &s.current), (1, &rules()));

        // Settings that could not be read are not written over from a menu.
        let unreadable = SettingsProblem::Unreadable("a bad line".into());
        let all = [Attr::Created, Attr::Accessed];
        assert_eq!(s.index(all[1], rules(), Some(&unreadable), 0), None);
        assert_eq!(refused(&s, all[1]).as_deref(), Some(UNREADABLE));

        // The engine has it on, and could not build the index: the same rules again.
        let now = with(&rules(), &all);
        let failed = SettingsProblem::NotApplied("a share is out of reach".into());
        assert_eq!(s.index(all[0], now.clone(), None, 0), None);
        assert_eq!(s.index(all[0], now.clone(), Some(&failed), 0), Some(now));
    }

    #[test]
    fn a_draft_keeps_what_another_window_changed_since() {
        let mut s = Settings::new(with(&rules(), &[Attr::Flags]));
        s.update(Edit::ShareRescan(5), 0);
        s.update(Edit::Attr(Attr::Owner, true), 0);
        let mut now = with(&rules(), &[Attr::Created]);
        now.places.push(engine::Place::leave_out("/h/tmp"));
        s.rebase(now.clone());
        assert_eq!(s.changes(), 2, "its own two");
        let sent = s.update(Edit::Apply, 0).unwrap();
        let mut both = with(&now, &[Attr::Owner]);
        both.share_rescan_hours = 5;
        assert_eq!(sent, both);
        // The engine has not saved it yet, and says what it had.
        s.rebase(now);
        assert_eq!((s.changes(), &s.current), (0, &both));
    }

    #[test]
    fn what_an_attribute_costs_is_said_the_same_everywhere() {
        for a in Attr::ALL {
            let cost = a.cost("");
            assert!(a.note().contains(&cost) && a.ask().contains(&cost), "{a:?}");
        }
        assert_eq!(Attr::Created.cost(""), "8 MB per million");
        assert!(Attr::Owner
            .note()
            .ends_with(" About 4 MB per million entries."));
        assert!(Attr::Flags
            .ask()
            .ends_with(" About 1 MB per million entries, and one new pass over your folders."));
        // Each column that needs an attribute has one here, the same.
        for c in Column::ALL {
            let mut kept = Attrs::NONE;
            if let Some(a) = Attr::of(c) {
                AttrsExt::set(&mut kept, a, true);
            }
            assert_eq!(kept.set(), c.facts().sort.needs(), "{c:?}");
        }
    }

    #[test]
    fn the_section_list_marks_the_section_scrolled_to() {
        let mut s = nav(1000.0);
        assert_eq!(s.nav.top(Section::Summon), 0.0);
        assert_eq!(s.nav.top(Section::Search), 200.0);
        assert_eq!(s.nav.current(), Section::Summon);
        s.page(Page::Scrolled(199.8, 1000.0));
        assert_eq!(s.nav.current(), Section::Search, "layout's rounding");
        s.page(Page::Scrolled(350.0, 1000.0));
        assert_eq!(s.nav.current(), Section::Folders);
        // At the end of the page, the last section, whose heading cannot reach the top.
        s.page(Page::Scrolled(1000.0, 1000.0));
        assert_eq!(s.nav.current(), Section::About);
    }

    #[test]
    fn a_jump_scrolls_to_the_heading_and_keeps_its_mark_where_the_page_ends() {
        let mut s = nav(750.0);
        s.nav.jump(Section::AlsoIndex);
        // The page can scroll only to 750, under Also index's 700 and Background's 800.
        s.page(Page::Scrolled(700.0, 750.0));
        assert_eq!(s.nav.current(), Section::AlsoIndex);
        s.nav.jump(Section::Background);
        s.page(Page::Scrolled(750.0, 750.0));
        assert_eq!(
            s.nav.current(),
            Section::Background,
            "not Memory, as the end says"
        );
        // Scrolled away by hand, the page's position counts again.
        s.page(Page::Scrolled(120.0, 750.0));
        assert_eq!(s.nav.current(), Section::Look);
    }

    #[test]
    fn only_a_step_that_marks_another_section_or_end_moves() {
        let mut s = nav(1000.0);
        assert!(!s.nav.moves(50.0, 1000.0), "still in the first 100 px");
        assert!(s.nav.moves(210.0, 1000.0), "into Search");
        assert!(s.nav.moves(10.0, 900.0), "a new end");
        s.nav.jump(Section::Folders);
        assert!(s.nav.moves(300.0, 1000.0), "the jump lands");
        s.page(Page::Scrolled(300.0, 1000.0));
        assert!(!s.nav.moves(310.0, 1000.0), "a step on, still in Folders");
    }

    /// Opening the page at a section (the welcome's Choose folders): the jump waits for the
    /// sections above it to be laid out, and is made by the last of them to report.
    #[test]
    fn a_jump_on_a_page_not_laid_out_waits_for_the_sections_above() {
        let mut s = Settings::new(rules());
        assert_eq!(s.nav.jump(Section::Folders), None);
        let mut made = None;
        for sec in Section::ALL.into_iter().filter(|s| s.on_page()) {
            if let Some(y) = s.nav.measured(sec, 100.0) {
                assert!(made.is_none(), "made once");
                made = Some((sec, y));
            }
        }
        let shown_above = Section::ALL[..Section::Folders as usize]
            .iter()
            .filter(|s| s.on_page())
            .count() as f32;
        assert_eq!(made, Some((Section::Folders, 100.0 * shown_above)));
        s.page(Page::Scrolled(100.0 * shown_above, 900.0));
        assert_eq!(s.nav.current(), Section::Folders);
        // Laid out, a jump is made at once, and nothing is left waiting.
        let look = s.nav.top(Section::Look);
        assert_eq!(s.nav.jump(Section::Look), Some(look));
        assert_eq!(s.nav.measured(Section::Memory, 120.0), None);
    }

    #[test]
    fn where_the_page_is_leaves_what_was_said_about_the_settings() {
        let mut s = Settings::new(rules());
        s.update(Edit::NameField("a/b".into()), 0);
        s.update(Edit::AddName, 0);
        s.done = Some("Settings saved.".into());
        s.page(Page::Measured(Section::Look, 80.0));
        s.page(Page::Scrolled(10.0, 500.0));
        assert!(s.problem.is_some());
        assert!(s.done.is_some());
    }

    #[test]
    fn changes_count_each_switch_name_and_folder() {
        let mut s = Settings::new(rules());
        assert_eq!(s.changes(), 0);
        s.update(Edit::SkipHidden(true), 0);
        s.update(Edit::RemoveName(0), 0);
        s.update(Edit::NameField("target".into()), 0);
        s.update(Edit::AddName, 0);
        s.update(Edit::Attr(Attr::Owner, true), 0);
        assert_eq!(s.changes(), 4);
        s.update(Edit::Discard, 0);
        assert_eq!(s.changes(), 0);
    }

    /// Background switches count as changes, and applying only them re-indexes nothing.
    #[test]
    fn background_switches_apply_without_a_reindex() {
        let mut s = Settings::new(rules());
        s.update(Edit::LowPriority(false), 10);
        s.update(Edit::WaitForIdle(false), 10);
        assert_eq!(s.changes(), 2);
        assert!(!s.rewalks());
        let sent = s.update(Edit::Apply, 10).expect("applied");
        assert!(!sent.background.low_priority && !sent.background.wait_for_idle);
        s.applied(Ok(()), &ready(10), true);
        assert!(s.applying.is_none());
        assert_eq!(s.done.as_deref(), Some("Settings saved."));

        s.update(Edit::WaitForIdle(true), 10);
        s.update(Edit::SkipHidden(true), 10);
        assert!(s.rewalks());
    }

    #[test]
    fn names_and_folders_are_checked() {
        let mut s = Settings::new(rules());
        for bad in ["", "a/b", "*", "node_modules"] {
            s.update(Edit::NameField(bad.into()), 0);
            s.update(Edit::AddName, 0);
            assert!(s.problem.is_some(), "{bad:?} was taken");
        }
        assert_eq!(s.changes(), 0);
        // The last folder marked Index stays: with none there is nothing to search.
        let mut s = Settings::new(Rules {
            places: vec![
                engine::Place::index("/h"),
                engine::Place::leave_out("/h/tmp"),
            ],
            ..Rules::default()
        });
        s.update(Edit::RemovePlace(0), 0);
        assert!(s.problem.is_some());
        s.update(Edit::PlaceIndex(0, false), 0);
        assert!(s.problem.is_some());
        assert_eq!(s.changes(), 0);
        s.update(Edit::RemovePlace(1), 0);
        assert_eq!(s.changes(), 1);
        // Picked folders: one outside every place is a new folder to walk.
        s.update(Edit::Picked(true, vec![PathBuf::from("/m/photos")]), 0);
        assert_eq!(places::rows(&s.draft.places).len(), 2);
        s.update(Edit::Picked(false, vec![PathBuf::from("/h/cache")]), 0);
        assert!(s
            .draft
            .places
            .contains(&engine::Place::leave_out("/h/cache")));
        // No other way leaves none marked Index either: leaving out the folder itself, or
        // stopping the share that is the only one.
        let only = |places: Vec<engine::Place>| {
            let mut s = Settings::new(Rules {
                places,
                ..Rules::default()
            });
            s.shares = Some(vec![engine::Share {
                path: PathBuf::from("/m/nas"),
                drive: None,
            }]);
            s
        };
        let mut s = only(vec![engine::Place::index("/h")]);
        s.update(Edit::Picked(false, vec![PathBuf::from("/h")]), 0);
        assert_eq!(s.problem.as_deref(), Some(LAST_PLACE));
        assert_eq!(s.draft.places, [engine::Place::index("/h")]);
        let mut s = only(vec![engine::Place::index("/m/nas")]);
        s.update(Edit::StopShare(PathBuf::from("/m/nas")), 0);
        assert_eq!(s.problem.as_deref(), Some(LAST_PLACE));
        assert_eq!(s.changes(), 0);
        let mut s = only(vec![engine::Place::index("/m/nas/a")]);
        s.update(Edit::IndexShare(PathBuf::from("/m/nas")), 0);
        assert_eq!(s.draft.places, [engine::Place::index("/m/nas")]);
        // Settings that had none to begin with are applied only once one is chosen.
        let mut s = Settings::new(Rules::default());
        s.update(Edit::SkipHidden(true), 0);
        assert!(s.update(Edit::Apply, 0).is_none());
        assert_eq!(s.problem.as_deref(), Some(LAST_PLACE));
        s.update(Edit::Picked(true, vec![PathBuf::from("/h")]), 0);
        assert!(s.update(Edit::Apply, 0).is_some());
    }

    fn ready(entries: u64) -> Status {
        Status::Ready {
            entries,
            unsaved: None,
        }
    }

    /// Settings with one change applied while the index holds `before` entries.
    fn applying(before: u64) -> Settings {
        let mut s = Settings::new(rules());
        s.update(Edit::SkipHidden(true), before);
        s.update(Edit::Apply, before).expect("applied");
        s
    }

    #[test]
    fn apply_sends_the_draft_and_follows_the_reindex() {
        let mut s = Settings::new(rules());
        assert_eq!(s.update(Edit::Apply, 10), None, "nothing to apply");
        s.update(Edit::SkipHidden(true), 10);
        let sent = s.update(Edit::Apply, 10).expect("applied");
        assert!(sent.skip_hidden);
        assert_eq!(s.changes(), 0);
        assert_eq!(s.update(Edit::Apply, 10), None, "one at a time");
        // Before the engine answers, what it says is about the index as it was.
        s.follow(&ready(10), true);
        assert!(s.applying.is_some());
        s.applied(Ok(()), &Status::CatchingUp(Progress::Starting), false);
        assert!(s.applying.as_ref().is_some_and(|a| a.saved));
        s.follow(&Status::CatchingUp(Progress::listing(4, None)), false);
        assert!(s.applying.is_some());
        s.follow(&ready(9), true);
        assert!(s.applying.is_none());
        assert_eq!(s.done.as_deref(), Some("Re-indexed. 9 entries, 1 fewer."));
    }

    #[test]
    fn a_new_share_rescan_interval_is_saved_without_a_reindex() {
        let mut s = Settings::new(rules());
        s.update(Edit::ShareRescan(168), 10);
        assert_eq!(s.changes(), 1);
        assert!(!s.rewalks());
        let sent = s.update(Edit::Apply, 10).expect("applied");
        assert_eq!(sent.share_rescan_hours, 168);
        // The engine stays ready: nothing to wait for.
        s.applied(Ok(()), &ready(10), true);
        assert!(s.applying.is_none());
        assert_eq!(s.done.as_deref(), Some("Settings saved."));
        // With another change, it re-indexes.
        s.update(Edit::ShareRescan(0), 10);
        s.update(Edit::SkipHidden(true), 10);
        assert_eq!(s.changes(), 2);
        assert!(s.rewalks());
    }

    #[test]
    fn turning_off_the_own_smb_client_is_saved_without_a_reindex() {
        let mut s = Settings::new(rules());
        s.update(Edit::OwnSmbClient(false), 10);
        assert_eq!(s.changes(), 1);
        assert!(!s.rewalks());
        let sent = s.update(Edit::Apply, 10).expect("applied");
        assert!(!sent.own_smb_client);
        s.applied(Ok(()), &ready(10), true);
        assert_eq!(s.done.as_deref(), Some("Settings saved."));
    }

    #[test]
    fn administrator_access_is_off_and_saved_without_a_reindex() {
        let mut s = Settings::new(rules());
        assert!(!s.draft.admin_access);
        s.update(Edit::AdminAccess(true), 10);
        assert_eq!((s.changes(), s.rewalks()), (1, false));
        let sent = s.update(Edit::Apply, 10).expect("applied");
        assert!(sent.admin_access);
    }

    #[test]
    fn sharing_listings_is_off_and_saved_without_a_reindex() {
        let mut s = Settings::new(rules());
        assert!(!s.draft.share_listings);
        s.update(Edit::ShareListings(true), 10);
        assert_eq!((s.changes(), s.rewalks()), (1, false));
        let sent = s.update(Edit::Apply, 10).expect("applied");
        assert!(sent.share_listings);
    }

    #[test]
    fn the_ready_of_a_walk_for_older_settings_does_not_end_it() {
        // Applied during the startup catch-up: that walk ends first, with the old settings.
        let mut s = applying(10);
        s.applied(
            Ok(()),
            &Status::CatchingUp(Progress::listing(3, None)),
            false,
        );
        s.follow(&ready(10), false);
        assert!(
            s.applying.is_some(),
            "the walk for the new settings is still to come"
        );
        assert_eq!(s.done, None);
        s.follow(&Status::CatchingUp(Progress::listing(2, None)), false);
        s.follow(&ready(8), true);
        assert_eq!(s.done.as_deref(), Some("Re-indexed. 8 entries, 2 fewer."));
    }

    #[test]
    fn a_walk_over_between_two_looks_still_ends_it() {
        // No CatchingUp is ever seen: the walk ran between the answer and the next change.
        let mut s = applying(10);
        s.applied(Ok(()), &ready(10), false);
        assert!(s.applying.is_some());
        s.follow(&ready(12), true);
        assert_eq!(s.done.as_deref(), Some("Re-indexed. 12 entries, 2 more."));
        // Or over already by the time the engine answers.
        let mut s = applying(10);
        s.applied(Ok(()), &ready(10), true);
        assert!(s.applying.is_none());
        assert_eq!(s.done.as_deref(), Some("Re-indexed. 10 entries."));
    }

    #[test]
    fn an_engine_that_does_not_follow_changes_only_saves() {
        for status in [
            Status::ReadOnly("another process owns the saved index".into()),
            Status::Failed("the walker panicked".into()),
        ] {
            let mut s = applying(10);
            s.applied(Ok(()), &status, false);
            assert!(s.applying.is_none(), "{status:?}");
            assert_eq!(s.done.as_deref(), Some(SAVED_FOR_LATER));
            assert_eq!(s.changes(), 0);
        }
    }

    #[test]
    fn a_refused_apply_keeps_the_draft_to_try_again() {
        let mut s = applying(10);
        s.applied(Err("the disk is full".into()), &ready(10), true);
        assert!(s.applying.is_none());
        assert_eq!(
            s.current,
            rules(),
            "the engine's settings, as they still are"
        );
        assert!(s.draft.skip_hidden);
        assert_eq!(s.changes(), 1);
        assert_eq!(s.done, None);
        // Typing does not hide why.
        s.update(Edit::NameField("t".into()), 10);
        s.update(Edit::SkipSystem(false), 10);
        assert_eq!(s.refused.as_deref(), Some("Not applied: the disk is full"));
        assert!(s.update(Edit::Apply, 10).is_some(), "it can be tried again");
        assert_eq!(s.refused, None);
    }

    #[test]
    fn an_unreadable_file_can_be_replaced_without_a_change() {
        let mut s = Settings::new(rules());
        s.engine_problem = Some(SettingsProblem::Unreadable(
            "the settings in x cannot be read".into(),
        ));
        let sent = s
            .update(Edit::Apply, 10)
            .expect("the file can be rewritten");
        assert_eq!(sent, rules());
        assert!(s.applying.as_ref().is_some_and(|a| !a.rewalk));
        s.applied(Ok(()), &ready(10), true);
        assert!(s.applying.is_none());
        assert_eq!(s.done.as_deref(), Some("Settings saved."));
    }

    #[test]
    fn a_name_left_out_twice_follows_the_platforms_case() {
        let mut s = Settings::new(rules());
        s.update(Edit::NameField("NODE_MODULES".into()), 0);
        s.update(Edit::AddName, 0);
        let folds = cfg!(any(windows, target_os = "macos"));
        assert_eq!(s.problem.is_some(), folds);
        assert_eq!(s.changes(), usize::from(!folds));
    }
}
