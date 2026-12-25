//! The group "Inside files": files that hold the words typed, as the index of the folders chosen
//! in Settings knows without reading any (`engine::KnownInside`).
//!
//! It goes by itself beside the runs of the names. The files of those folders are listed once for
//! the letters typed of a word, and a change on disk leaves the group as it is: it is looked for
//! again a little later (`App::follow_known`), so that however many files the folders have, the
//! names follow the disk as quickly.

use crate::*;
use engine::{KnownFiles, KnownInside};
use iced::futures::channel::mpsc;
use iced::futures::{stream, FutureExt, Stream, StreamExt};
use std::sync::atomic::AtomicBool;

/// How long a new search waits before it reads the lines shown under the group's files: a word
/// still being typed opens none.
const LINES_AFTER: Duration = Duration::from_millis(300);

/// How long lines wait for others to be read, to show with them.
const LINES_GATHER: Duration = Duration::from_millis(16);

/// How many times as long as the last look for the files took it rests before one that follows a
/// change, and the least and the most: where files change all the time, that is a twentieth of
/// one core.
const FOLLOW_REST: u32 = 20;
const FOLLOW_LEAST: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 1000 });
const FOLLOW_MOST: Duration = Duration::from_secs(15);

/// The group's files, and the looks for them.
#[derive(Default)]
pub struct Group {
    /// The search for the words inside files, and the order; none where there is no group.
    of: Option<(Query, Sort)>,
    /// What the words are looked for among, listed once for every letter typed of them.
    listing: Option<Listing>,
    /// The one after a change on disk, until the look that has it listed is done.
    next: Option<Listing>,
    /// The files that hold the words, which the list shows.
    found: Option<Arc<KnownInside>>,
    /// Whether they are of this search, or none are known to be.
    came: bool,
    /// The number of the newest look. An older one stops, and what it brings is dropped.
    newest: Arc<AtomicU64>,
    /// The look under way.
    looking: Option<Look>,
    /// When the last one was done, and how long it took.
    looked: Option<(Instant, Duration)>,
    /// Something changed since the newest look began.
    behind: bool,
    /// Another look is to follow, and rests until then.
    rests: bool,
    /// Counts what `found` was, so that rows and lines read of an older one are dropped.
    shown: Arc<AtomicU64>,
    /// Whether lines were read for this search.
    lines_read: bool,
    /// The look of a re-run that is not gathered with the rest of it (`App::rerun_quietly`).
    pub(crate) apart: Option<Task<Message>>,
}

/// How a look for the group's files goes on.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// Its message is gathered with those of the run that began it: the next run drops it.
    WithRun,
    Apart,
}

/// The files of the chosen folders, whose listing ends once this is dropped.
struct Listing {
    files: Arc<KnownFiles>,
    over: Arc<AtomicBool>,
}

impl Listing {
    /// `None` where no index of words can tell of the search `of`.
    fn new(engine: &Engine, of: &(Query, Sort)) -> Option<Listing> {
        let over = Arc::new(AtomicBool::new(false));
        let ends = over.clone();
        let files = engine.known_files(&of.0, of.1, move || ends.load(Ordering::Relaxed))?;
        Some(Listing { files, over })
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
    }
}

impl Group {
    /// How many files an index of words told of, whether they hold the words or not.
    pub(crate) fn known(&self) -> u64 {
        self.found.as_ref().map_or(0, |k| k.known())
    }

    fn newest(&self) -> u64 {
        self.newest.load(Ordering::Relaxed)
    }

    fn shown(&self) -> u64 {
        self.shown.load(Ordering::Relaxed)
    }

    /// Until the next look that follows a change.
    fn rest(&self) -> Duration {
        self.looked.map_or(FOLLOW_LEAST, |(at, took)| {
            let rest = (FOLLOW_REST * took).clamp(FOLLOW_LEAST, FOLLOW_MOST);
            rest.saturating_sub(at.elapsed())
        })
    }
}

/// Rows `offset..offset + limit` of `known`, whose lines are still to be read.
fn items(known: &KnownInside, offset: usize, limit: usize, words: &[String]) -> Vec<Item> {
    let rows = known.rows(offset, limit).into_iter();
    rows.map(|row| Item {
        quote: Some(String::new()),
        quote_due: true,
        ..Item::new(row, words)
    })
    .collect()
}

/// What `lines` brings, those that come together at once, and whether they are the last.
fn gathered<T: Send + 'static>(
    lines: mpsc::UnboundedReceiver<T>,
) -> impl Stream<Item = (Vec<T>, bool)> {
    use tokio::time::{timeout_at, Instant};
    stream::unfold(Some(lines), |lines| async move {
        let mut lines = lines?;
        let mut some = Vec::new();
        let mut goes: Option<Instant> = None;
        let last = loop {
            let next = match goes {
                None => Ok(lines.next().await),
                Some(at) => timeout_at(at, lines.next()).await,
            };
            match next {
                Ok(Some(line)) => {
                    some.push(line);
                    goes.get_or_insert_with(|| Instant::now() + LINES_GATHER);
                }
                Ok(None) => break true,
                Err(_) => break false,
            }
        };
        Some(((some, last), (!last).then_some(lines)))
    })
}

impl App {
    /// What looks for the files known to hold the words of `q`, for the group below its names;
    /// `None` when there can be none. For a `quiet` re-run, where the group shows, only what
    /// changed is looked for, a little later (`Group::apart`).
    pub(crate) fn look_known(
        &mut self,
        q: &Query,
        quiet: bool,
    ) -> Option<BoxFuture<'static, Message>> {
        let Some(q) = q.inside_files() else {
            self.list.set_inside(Vec::new(), 0);
            self.let_known_go();
            return None;
        };
        let of = (q, self.order.sort());
        let same = quiet && self.group.of.as_ref() == Some(&of);
        let Some(new) = Listing::new(&self.engine, &of) else {
            self.list.set_inside(Vec::new(), 0);
            self.let_known_go();
            // There may be such an index later (`words_kept`).
            (self.group.of, self.group.came) = (Some(of), true);
            self.offer_the_rest();
            return None;
        };
        let mut last = self.group.listing.take();
        if let Some(old) = last.take_if(|l| !l.files.serves(&new.files)) {
            let_go(old);
        }
        if same && last.is_some() && self.group.looking != Some(Look::WithRun) {
            self.group.listing = last;
            if !self.group.came {
                self.list.expect_inside();
            }
            self.group.apart = Some(self.follow_known());
            return None;
        }
        // What changed since these were listed is looked for next (`known_came`): letters would
        // otherwise wait for a new list each time a file changes.
        let listing = last.unwrap_or(new);
        let files = listing.files.clone();
        let g = &mut self.group;
        g.listing = Some(listing);
        if let Some(next) = g.next.take() {
            let_go(next);
        }
        g.shown.fetch_add(1, Ordering::Relaxed);
        (g.came, g.lines_read) = (false, false);
        // Nearly every file holds a letter. They are listed now, for the next one.
        if !of.0.content.iter().any(|w| w.chars().nth(1).is_some()) {
            self.list.set_inside(Vec::new(), 0);
            let g = &mut self.group;
            g.newest.fetch_add(1, Ordering::Relaxed);
            (g.of, g.looking, g.rests) = (None, None, false);
            let_go(g.found.take());
            return Some(worker(move || files.begin(), |()| Message::Noop));
        }
        self.list.expect_inside();
        g.of = Some(of.clone());
        Some(self.look(of.0, files, if quiet { Look::Apart } else { Look::WithRun }))
    }

    fn look(
        &mut self,
        q: Query,
        files: Arc<KnownFiles>,
        goes: Look,
    ) -> BoxFuture<'static, Message> {
        let (words, most) = (self.list_words(), self.list.inside_wanted());
        let g = &mut self.group;
        let look = g.newest.fetch_add(1, Ordering::Relaxed) + 1;
        (g.looking, g.behind, g.rests) = (Some(goes), false, false);
        let newest = g.newest.clone();
        let find = move || {
            let known = files.look(&q, &|| newest.load(Ordering::Relaxed) != look)?;
            let items = items(&known, 0, most, &words);
            Some((Arc::new(known), items))
        };
        let find = or_if_lost(find, None);
        let find = move || {
            let began = Instant::now();
            (find(), began.elapsed())
        };
        worker(find, move |(found, took)| Message::Known {
            look,
            took,
            found,
        })
    }

    /// Let go of the files found and of those listed, whose index would stay in memory.
    pub(crate) fn let_known_go(&mut self) {
        let g = &mut self.group;
        g.newest.fetch_add(1, Ordering::Relaxed);
        g.shown.fetch_add(1, Ordering::Relaxed);
        let old = (g.found.take(), g.listing.take(), g.next.take());
        self.group = Group {
            newest: g.newest.clone(),
            shown: g.shown.clone(),
            looked: g.looked,
            ..Group::default()
        };
        if old.0.is_some() || old.1.is_some() {
            let_go(old);
        }
    }

    pub(crate) fn known_came(
        &mut self,
        look: u64,
        took: Duration,
        found: Option<(Arc<KnownInside>, Vec<Item>)>,
    ) -> Task<Message> {
        if look != self.group.newest() {
            let_go(found);
            return Task::none();
        }
        let (known, items) = found.unzip();
        let total = known.as_ref().map_or(0, |k| k.count());
        let g = &mut self.group;
        g.looked = Some((Instant::now(), took));
        (g.looking, g.came) = (None, true);
        g.shown.fetch_add(1, Ordering::Relaxed);
        let_go(std::mem::replace(&mut g.found, known));
        if let Some(next) = g.next.take() {
            let_go(g.listing.replace(next));
        }
        let current = g.listing.as_ref().is_none_or(|l| l.files.is_current());
        let follow = match g.behind || !current {
            true => self.follow_known(),
            false => Task::none(),
        };
        self.offer_the_rest();
        self.list
            .set_inside(items.unwrap_or_default(), total as usize);
        Task::batch([
            follow,
            self.read_more_known(),
            self.fetch(),
            self.load_preview(),
        ])
    }

    /// Whether `found` is what the group shows already: nothing is drawn for it.
    pub(crate) fn shows_known(
        &self,
        look: u64,
        found: Option<&(Arc<KnownInside>, Vec<Item>)>,
    ) -> bool {
        let g = &self.group;
        let of = |k: &Arc<KnownInside>| (k.count(), k.known());
        let items = found.map_or(&[][..], |(_, items)| items);
        look != g.newest()
            || (g.came
                && g.found.as_ref().map(of) == found.map(|(k, _)| of(k))
                && self.list.shows_inside(items))
    }

    /// The index of names or that of words changed: look for the group's files again, once it
    /// rested from the last time. They stay as they are until then.
    pub(crate) fn follow_known(&mut self) -> Task<Message> {
        let g = &mut self.group;
        if g.of.is_none() {
            return Task::none();
        }
        g.behind = true;
        if g.looking.is_some() || std::mem::replace(&mut g.rests, true) {
            return Task::none();
        }
        after(g.rest(), Message::FollowKnown(g.newest()))
    }

    /// The index of words has others now.
    pub(crate) fn words_kept(&mut self) -> Task<Message> {
        if self.unseen() {
            self.behind = true;
            return Task::none();
        }
        self.follow_known()
    }

    /// Rested since `look`, look for what changed.
    pub(crate) fn look_again(&mut self, look: u64) -> Task<Message> {
        if look != self.group.newest() {
            return Task::none();
        }
        self.group.rests = false;
        if self.unseen() {
            self.behind = true;
            return Task::none();
        }
        let Some(of) = self.group.of.clone() else {
            return Task::none();
        };
        let Some(new) = Listing::new(&self.engine, &of) else {
            return Task::none();
        };
        let last = self.group.listing.as_ref();
        let last = last.filter(|l| l.files.is_current() && l.files.serves(&new.files));
        let files = match last {
            // Only the words kept are others.
            Some(l) => l.files.clone(),
            None => {
                let files = new.files.clone();
                self.group.next = Some(new);
                files
            }
        };
        Task::perform(self.look(of.0, files, Look::Apart), |m| m)
    }

    /// More of the group's rows, for all of them to show.
    pub(crate) fn more_known(
        &mut self,
        shown: u64,
        offset: usize,
        items: Vec<Item>,
    ) -> Task<Message> {
        if shown == self.group.shown() {
            self.list.add_inside(offset, items);
        }
        self.fetch()
    }

    /// Show all of the group, or its first few rows again.
    pub(crate) fn toggle_known(&mut self) -> Task<Message> {
        self.list.toggle_inside();
        Task::batch([self.read_more_known(), self.fetch(), self.load_preview()])
    }

    /// Read the rows it is to show and has not.
    fn read_more_known(&mut self) -> Task<Message> {
        let more = self.list.inside_missing();
        let Some((known, r)) = self.group.found.clone().zip(more) else {
            return Task::none();
        };
        let (shown, words) = (self.group.shown(), self.list_words());
        let offset = r.start;
        blocking(
            move || items(&known, offset, r.len(), &words),
            move |items| Message::MoreKnown {
                shown,
                offset,
                items,
            },
        )
    }

    /// Bring the group into view, from the status bar.
    pub(crate) fn show_known(&mut self) -> Task<Message> {
        if !self.list.has_inside() {
            return Task::none();
        }
        self.note_moved();
        self.glide = None;
        self.set_top_at(None);
        let header = self.list.group_at();
        self.list.select(header + 1);
        self.list.scroll = self.list.top(header).min(self.list.max_scroll());
        Task::batch([self.fetch(), self.load_preview()])
    }

    /// Read the lines of the group's rows in view.
    pub(crate) fn read_known_lines(&mut self) -> Task<Message> {
        let Some(known) = self.group.found.clone() else {
            return Task::none();
        };
        let Some(r) = self.list.next_inside_quotes() else {
            return Task::none();
        };
        let wait = match std::mem::replace(&mut self.group.lines_read, true) {
            true => Duration::ZERO,
            false => LINES_AFTER,
        };
        let (shown, now) = (self.group.shown(), self.group.shown.clone());
        let past = move || now.load(Ordering::Relaxed) != shown;
        let (tx, rx) = mpsc::unbounded();
        let stop = past.clone();
        let read = move || {
            known.read_lines(r.start, r.len(), &stop, &|i, line| {
                let _ = tx.unbounded_send((r.start + i, line));
            });
        };
        let lines = async move {
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            if !past() {
                tokio::task::spawn_blocking(read);
            }
            gathered(rx)
        };
        Task::run(lines.flatten_stream(), move |(lines, last)| {
            Message::KnownLines { shown, lines, last }
        })
    }

    /// Lines of the group's files, the `last` of those asked for or not: each shows as soon as
    /// it is read, as one long document would hold up the others.
    pub(crate) fn known_lines(
        &mut self,
        shown: u64,
        lines: Vec<(usize, String)>,
        last: bool,
    ) -> Task<Message> {
        if shown != self.group.shown() {
            return Task::none();
        }
        let words = self.list_words();
        self.list.put_inside_quotes(lines, last, &words);
        match last {
            true => self.fetch(),
            false => Task::none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::found::Find;
    use crate::testing::{messages, run};
    use engine::{Recall, Recalled, TextSource, Unread};

    /// Reads `.txt` files, and has an index of those in `kept`: which of them hold `word`.
    #[derive(Clone)]
    struct Kept {
        kept: PathBuf,
        word: String,
        reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl TextSource for Kept {
        fn extensions(&self) -> &[&[u8]] {
            &[b"txt"]
        }

        fn text(
            &self,
            path: &Path,
            _: u64,
            _: i64,
            _: &dyn Fn() -> bool,
            take: &mut dyn FnMut(&str) -> bool,
        ) -> Result<(), Unread> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let text = std::fs::read_to_string(path).map_err(|_| Unread::Refused)?;
            take(&text);
            Ok(())
        }

        fn recall(
            &self,
            words: &[String],
            _: &(dyn Fn() -> bool + Sync),
        ) -> Option<Box<dyn Recall>> {
            Some(Box::new(Kept {
                word: words[0].clone(),
                ..self.clone()
            }))
        }

        /// The number that names a file; one elsewhere has none.
        fn recall_id(&self, path: &Path, _: u64, _: i64) -> u64 {
            let name = path.file_stem().and_then(|n| n.to_str());
            let number = name.and_then(|n| n.parse().ok()).unwrap_or(99);
            match path.starts_with(&self.kept) {
                true => number,
                false => u64::MAX,
            }
        }

        fn recalls(&self) -> Vec<PathBuf> {
            let some = !self.kept.as_os_str().is_empty();
            some.then(|| self.kept.clone()).into_iter().collect()
        }
    }

    impl Recall for Kept {
        fn of(&self, id: u64) -> Recalled {
            match id {
                u64::MAX => Recalled::Unknown,
                0..14 if self.word == "budget" => Recalled::Holds,
                _ => Recalled::Lacks,
            }
        }
    }

    /// A window over a folder with `names` in it, a folder `kept` of 14 files that hold the word
    /// budget and one that does not, and three files elsewhere.
    fn window(names: &[&str]) -> (App, Kept, testkit::TempDir) {
        let dir = testkit::TempDir::new();
        let kept = dir.join("kept");
        std::fs::create_dir(&kept).unwrap();
        for n in names {
            std::fs::write(dir.join(n), "").unwrap();
        }
        for i in 0..14 {
            let text = format!("Title\nThe budget for {i}\n");
            std::fs::write(kept.join(format!("{i:02}.txt")), text).unwrap();
        }
        std::fs::write(kept.join("other.txt"), "nothing").unwrap();
        for i in 0..3 {
            std::fs::write(dir.join(format!("else{i}.txt")), "a budget").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let source = Kept {
            kept,
            word: String::new(),
            reads: Default::default(),
        };
        engine.set_text_source(Some(Arc::new(source.clone())), Default::default());
        let mut app = App::blank(engine);
        app.list.height = 1000.0;
        (app, source, dir)
    }

    fn search(app: &mut App, text: &str) {
        let task = app.update(Message::QueryChanged(text.into()));
        run(app, task);
    }

    fn quote(app: &App, i: usize) -> String {
        app.list.get(i).unwrap().quote.clone().unwrap()
    }

    #[test]
    fn files_known_to_hold_the_words_show_under_the_names() {
        let (mut app, source, _dir) = window(&["budget.md"]);
        search(&mut app, "budget");
        assert_eq!(app.list.inside_total(), 14);
        // A name, the header, three files, and the offer to read the others.
        assert_eq!(app.list.row_count(), 1 + 1 + 3 + 1);
        assert_eq!(app.files_inside(), Some(3));
        assert_eq!(app.look_inside.as_ref().unwrap().known, 15);
        assert_eq!(app.selected_item().unwrap().row.name, "budget.md");
        assert!(app.found_by().is_empty(), "found by its name");
        assert!(app.group.listing.is_some(), "for the next letter");
        // Only the lines that show were read.
        assert!(quote(&app, 2).starts_with("The budget for "));
        assert_eq!(app.list.get(2).unwrap().quote_hits, [(4, 10)]);
        assert_eq!(source.reads.load(Ordering::Relaxed), 3);
        // Enter on the header shows them all, and again the first few.
        let _ = app.update(Message::Move(1));
        assert!(app.selected_item().is_none());
        let task = app.update(Message::Open);
        run(&mut app, task);
        assert_eq!(app.list.row_count(), 1 + 1 + 14 + 1);
        assert!((2..16).all(|i| quote(&app, i).starts_with("The budget for ")));
        let _ = app.update(Message::Click(1));
        assert_eq!(app.list.row_count(), 1 + 1 + 3 + 1);
        // From the status bar, to the first of them.
        let task = app.update(Message::ShowKnown);
        run(&mut app, task);
        assert!(app
            .selected_item()
            .unwrap()
            .row
            .path
            .starts_with(&source.kept));
    }

    #[test]
    fn with_no_names_the_files_are_what_is_found() {
        let (mut app, source, _dir) = window(&[]);
        search(&mut app, "budget");
        assert_eq!(app.list.row_count(), 1 + list::INSIDE_ALONE + 1);
        assert_eq!(app.list.selected, 1);
        assert_eq!(app.found_by(), Find::new(&["budget".into()]));
        assert!(app
            .selected_item()
            .unwrap()
            .row
            .path
            .starts_with(&source.kept));
        assert!(!app.enter_looks_inside(), "Enter opens the file");
        // Up from the first one is the header, which has more to show; without that, nothing is
        // there to stop at.
        let _ = app.update(Message::Move(-1));
        assert_eq!(app.list.selected, 0);
        search(&mut app, "budgets");
        assert!(!app.list.has_inside());
        assert!(app.list.is_empty() && app.enter_looks_inside());
    }

    #[test]
    fn a_run_typed_past_brings_no_files_and_a_letter_looks_for_none() {
        let (mut app, _source, _dir) = window(&["budget.md"]);
        search(&mut app, "budget");
        let look = app.group.newest();
        let known = app.group.found.clone().unwrap();
        for letter in ["b", "ב"] {
            search(&mut app, letter);
            assert!(app.group.found.is_none() && !app.list.has_inside());
            assert!(app.group.listing.is_some(), "listed for the next letter");
        }
        let _ = app.update(Message::Known {
            look,
            took: Duration::ZERO,
            found: Some((known, Vec::new())),
        });
        assert!(app.group.found.is_none());
        // Nor does a search inside files, which has its own rows.
        search(&mut app, "content:budget");
        assert!(app.group.listing.is_none() && !app.list.has_inside());
        assert_eq!(app.list.total, 17);
    }

    /// The files are listed once, by the first letter's look, though it was typed past and
    /// something changed on disk since.
    #[test]
    fn letters_typed_on_share_a_listing() {
        let (mut app, source, dir) = window(&["budget.md"]);
        let listing = |app: &App| Arc::as_ptr(&app.group.listing.as_ref().unwrap().files);
        let _ = app.update(Message::QueryChanged("bu".into()));
        let first = listing(&app);
        std::fs::write(source.kept.join("13b.txt"), "A budget").unwrap();
        app.engine.index_once();
        let task = app.update(Message::QueryChanged("budget".into()));
        assert_eq!(listing(&app), first);
        // What changed is looked for right after.
        run(&mut app, task);
        assert_ne!(listing(&app), first);
        assert!(app.group.listing.as_ref().unwrap().files.is_current());
        // Another folder is another listing.
        let second = listing(&app);
        let _ = app.update(Message::QueryChanged("budget size:>0".into()));
        assert_ne!(listing(&app), second);
        drop(dir);
    }

    /// What was found holds on to the index it was found in: it goes once nothing shows it.
    #[test]
    fn the_files_go_with_the_search_that_found_them() {
        let (mut app, _source, _dir) = window(&["budget.md"]);
        let holds = |app: &App| app.group.found.is_some() || app.group.listing.is_some();
        for next in ["", "size:>abc"] {
            search(&mut app, "budget");
            assert!(holds(&app));
            search(&mut app, next);
            assert!(!holds(&app), "{next}");
        }
        search(&mut app, "budget");
        app.settings_open = true;
        let _ = app.fall_behind();
        assert!(!holds(&app));
        app.settings_open = false;
        let task = app.catch_up();
        run(&mut app, task);
        assert!(holds(&app) && app.list.inside_total() == 14);
    }

    #[test]
    fn files_of_a_folder_turned_off_are_to_be_read_again() {
        let (mut app, source, _dir) = window(&["budget.md"]);
        search(&mut app, "budget");
        assert_eq!(app.files_inside(), Some(3));
        let off = Kept {
            kept: PathBuf::new(),
            ..source
        };
        app.engine
            .set_text_source(Some(Arc::new(off)), Default::default());
        search(&mut app, "budge");
        assert!(!app.list.has_inside());
        assert_eq!(app.files_inside(), Some(18));
    }

    /// After a change to the index every file is listed anew, which the names do not wait for.
    #[test]
    fn a_change_brings_the_names_before_the_files() {
        let (mut app, source, _dir) = window(&["budget.md"]);
        search(&mut app, "budget");
        std::fs::write(source.kept.join("other.txt"), "A budget now").unwrap();
        std::fs::remove_file(source.kept.join("00.txt")).unwrap();
        app.engine.index_once();
        let made = messages(app.rerun_quietly());
        let follow = |m: &Message| matches!(m, Message::FollowKnown(_));
        let (follow, names): (Vec<_>, Vec<_>) = made.into_iter().partition(follow);
        assert_eq!((follow.len(), names.len()), (1, 1));
        let Some(Message::Together(all)) = names.first() else {
            panic!("{names:?}");
        };
        let group = |m: &Message| matches!(m, Message::Known { .. } | Message::KnownLines { .. });
        assert!(!all.iter().any(group));
        // Other changes meanwhile are followed with this one.
        assert_eq!(app.follow_known().units(), 0);
        for m in names {
            let task = app.update(m);
            run(&mut app, task);
        }
        assert!(app.list.has_inside() && app.list.inside_total() == 14);
        assert!(!app.waiting() && quote(&app, 2).starts_with("The budget for "));
        for m in follow {
            assert!(app.is_old_news(&m));
            let task = app.update(m);
            run(&mut app, task);
        }
        assert_eq!(app.list.inside_total(), 13);
    }

    /// The words of a file just read, or the first of all, are found without another letter; a
    /// look that finds the same draws nothing.
    #[test]
    fn words_kept_since_show_by_themselves() {
        let (mut app, source, _dir) = window(&["budget.md"]);
        let none = Kept {
            kept: PathBuf::new(),
            ..source.clone()
        };
        let set = |app: &App, source: Kept| {
            let source: Arc<dyn TextSource> = Arc::new(source);
            app.engine.set_text_source(Some(source), Default::default());
        };
        set(&app, none);
        search(&mut app, "budget");
        assert!(!app.list.has_inside());
        set(&app, source);
        let task = app.words_kept();
        run(&mut app, task);
        assert_eq!(app.list.inside_total(), 14);
        let news = |app: &mut App| {
            let task = app.words_kept();
            let [again] = &messages(task)[..] else {
                panic!("one message, to look again");
            };
            let task = app.update(again.clone());
            let [found] = &messages(task)[..] else {
                panic!("one message, with what was found");
            };
            assert!(matches!(found, Message::Known { .. }));
            let old = app.is_old_news(found);
            let task = app.update(found.clone());
            run(app, task);
            old
        };
        assert!(news(&mut app));
        app.list.forget();
        assert!(!news(&mut app) && app.list.inside_total() == 14);
        // Not while something else shows.
        app.settings_open = true;
        assert!(app.words_kept().units() == 0 && app.behind);
    }

    /// One that takes long holds up only itself.
    #[test]
    fn lines_show_as_they_are_read() {
        let (tx, rx) = mpsc::unbounded();
        let slow = async move {
            tx.unbounded_send(1).unwrap();
            tx.unbounded_send(2).unwrap();
            tokio::time::sleep(LINES_GATHER * 20).await;
            tx.unbounded_send(3).unwrap();
        };
        let rt = tokio::runtime::Builder::new_current_thread();
        let rt = { rt }.enable_time().build().unwrap();
        let (_, came) =
            rt.block_on(async { iced::futures::join!(slow, gathered(rx).collect::<Vec<_>>()) });
        assert_eq!(came, [(vec![1, 2], false), (vec![3], true)]);
    }

    /// The summoned window is as high as its rows, those with a line of text under them too.
    #[test]
    fn the_summoned_window_has_room_for_the_lines() {
        let (mut app, _source, _dir) = window(&["budget.md"]);
        search(&mut app, "size:>=0 budget");
        assert!(app.top.is_empty() && app.list.has_inside() && app.header_shows());
        let around = view::results_top(&app) + tokens::FOOTER + 1.0;
        let rows = app.list.content_height() as f32;
        assert_eq!(app.summon_height(), around + rows);
    }
}
