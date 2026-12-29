//! What the preview pane shows, and reading it.

use crate::found::Find;
use crate::*;

/// How long the pane goes on showing the last entry while the preview of the one selected since is
/// read. Nearly every file is read by then, a large photo too, and the pane goes from the one to
/// the other in one step; emptied at once, it flashed at every file. Past this the pane would seem
/// not to follow the selection.
const HOLD: Duration = Duration::from_millis(300);

/// The entry the preview pane shows (`App::pane_item`).
#[derive(Debug, Default)]
pub(crate) struct Standing {
    /// The one it shows with all there is of it, its preview too, if it does.
    item: Option<Item>,
    /// It shows that one still, though another is selected by now, which is being read.
    held: bool,
    /// The number of this hold, so that the end of an earlier one does not end it.
    hold: u64,
    /// The read further into its file that was given up for the other one.
    given_up: Option<preview::Ask>,
}

impl App {
    /// The entry the preview pane shows: the selected one, or for a moment (`HOLD`) still the one
    /// it showed before. Never the name of one over the contents of the other. The buttons in the
    /// pane act on the selection all the same.
    pub fn pane_item(&self) -> Option<&Item> {
        match self.standing.held {
            true => self.standing.item.as_ref(),
            false => self.selected_item(),
        }
    }

    /// Whether the pane still shows an entry that is no longer the selected one.
    pub(crate) fn pane_held(&self) -> bool {
        self.standing.held
    }

    /// Whether the pane shows an entry whose preview is still being read.
    pub fn pane_waits(&self) -> bool {
        !self.standing.held && self.selected_item().is_some() && !self.whole()
    }

    /// Whether all there is of the selected entry is at hand: its preview, or that it has none.
    fn whole(&self) -> bool {
        let path = self.selected_item().map(|i| &i.row.path);
        let read = self
            .shown
            .as_ref()
            .is_some_and(|p| Some(&p.ask.path) == path);
        path.is_some() && (read || !self.previewable())
    }

    /// The pane shows the selected entry. A phone's page is opened for one entry at a time, and
    /// never on another.
    pub(crate) fn stand(&mut self) {
        let seen = self.preview_on() && !self.paged() && self.whole();
        self.unstand();
        self.standing.item = self.selected_item().filter(|_| seen).cloned();
    }

    /// The pane keeps nothing for the next entry.
    pub(crate) fn unstand(&mut self) {
        self.standing = Standing {
            hold: self.standing.hold,
            ..Standing::default()
        };
    }

    /// The entry the pane shows is no longer the selected one, whose own preview is not at hand
    /// yet: it stays for a moment if it was whole, else the pane is without a preview until then.
    /// `reading` is what was being read until now.
    fn hold_pane(&mut self, reading: Option<preview::Ask>) -> Task<Message> {
        if self.standing.held {
            return Task::none();
        }
        let Some(item) = &self.standing.item else {
            self.show(None);
            return Task::none();
        };
        self.standing.given_up = reading.filter(|ask| ask.path == item.row.path);
        self.standing.held = true;
        self.standing.hold += 1;
        after(HOLD, Message::PaneWaited(self.standing.hold))
    }

    /// Hold `hold` is over, and the selected entry's preview is not read yet.
    pub(crate) fn pane_waited(&mut self, hold: u64) -> Task<Message> {
        if !self.standing.held || self.standing.hold != hold {
            return self.same();
        }
        let selected = self.selected_item().map(|i| &i.row.path);
        if self.shown.as_ref().map(|p| &p.ask.path) != selected {
            self.show(None);
        }
        if self.asking.is_some() {
            return Task::none();
        }
        // A search takes long, or cannot run: the last one's rows still stand, and the pane goes
        // by them.
        self.load_entry()
    }

    /// The selected entry itself is still being read.
    pub(crate) fn await_entry(&mut self) -> Task<Message> {
        let reading = self.asking.take();
        self.want_preview(None);
        self.hold_pane(reading)
    }

    /// Another search begins: what it finds is not known yet.
    pub(crate) fn await_rows(&mut self) -> Task<Message> {
        match self.standing.item {
            Some(_) => self.await_entry(),
            None => Task::none(),
        }
    }

    /// The entry the pane still shows is the selected one again, before another was read: what
    /// was wanted of it is read after all.
    fn stay_after_all(&mut self) -> Task<Message> {
        let given_up = self.standing.given_up.take();
        self.stand();
        self.want_preview(None);
        match (self.preview_need.take(), given_up) {
            (Some((first, last)), _) => self.preview_lines(first, last),
            (None, Some(ask)) => self.read_preview(ask),
            (None, None) => Task::none(),
        }
    }

    /// Whether the list still has the last search's rows, and the person chose none of them.
    fn rows_due(&self) -> bool {
        let due = self.run.handle.is_some() && self.rows_seq != self.seq;
        due && !self.moved && self.selected_top().is_none()
    }

    /// Whether the selected line is a result that is still to be fetched.
    pub(crate) fn entry_to_come(&self) -> bool {
        let listed = !self.home() && !self.on_lead() && self.selected_top().is_none();
        listed && self.list.selection_to_come()
    }

    /// Whether the selected entry gets a preview read (a folder's is what it holds): not an
    /// app, an app's launcher or a page of the settings (no file a person wants to read; in the first view, an opened
    /// app is its launcher). The pane shows their actions at once rather than waiting.
    pub fn previewable(&self) -> bool {
        let app = self.selected_top().is_some_and(|t| t.of != Top::Hit);
        let home = self.home();
        self.selected_item().is_some_and(|i| {
            let r = &i.row;
            !app && !i.page && !(home && engine::apps::is_launcher(&r.path))
        })
    }

    /// Read the selected entry's preview, unless it shows or is being read already, for a pane
    /// that shows one: on a phone (`paged`) also before the page does, so that a tap finds it
    /// ready. The disk space window has none.
    pub(crate) fn load_preview(&mut self) -> Task<Message> {
        // The rows load it as they come.
        if self.rows_due() {
            return Task::none();
        }
        self.load_entry()
    }

    fn load_entry(&mut self) -> Task<Message> {
        if self.space.is_some() {
            return Task::none();
        }
        if self.entry_to_come() {
            return self.await_entry();
        }
        let row = self.selected_item().map(|i| &i.row);
        let Some(row) = row.filter(|_| self.previewable()) else {
            self.drop_preview();
            // An app is shown whole without one.
            self.stand();
            return Task::none();
        };
        let shown = self.shown.as_ref().filter(|p| p.ask.path == row.path);
        if !(self.preview_on() || self.paged()) {
            if shown.is_none() {
                self.drop_preview();
            }
            self.unstand();
            return self.rest_previews();
        }
        let mut ask = preview::Ask::new(row.path.clone(), row.size, row.modified, self.tokens.dark)
            .folder(row.is_dir)
            .sized(self.pane_width(), self.scale.unwrap_or(1.0))
            .finding(self.found_by());
        // The same file again (the index changed, the theme did): keep the depth, sheet and
        // window shown, so the pane does not jump back to the first lines. Found by other words,
        // it goes to where those are.
        let same_words = |p: &&Arc<preview::Preview>| !ask.seek || p.ask.find == ask.find;
        if let Some(p) = shown.filter(same_words) {
            ask.seek = false;
            ask.depth = p.ask.depth;
            ask.part = p.ask.part;
            ask.from = p.ask.from;
        }
        let (same, here) = (shown.is_some_and(|p| p.ask == ask), shown.is_some());
        if same && self.standing.held {
            return self.stay_after_all();
        }
        if here {
            self.stand();
        }
        if same || self.asking.as_ref() == Some(&ask) {
            return Task::none();
        }
        let reading = self.asking.take();
        let read = self.read_preview(ask);
        if here || self.asking.is_none() {
            return read;
        }
        Task::batch([self.hold_pane(reading), read])
    }

    /// The words that found the selected file by its text: its row shows a line of that. None for
    /// one found by its name.
    pub(crate) fn found_by(&self) -> Find {
        let inside = self.selected_item().is_some_and(|i| i.quote.is_some());
        let run = self.run.handle.as_ref().filter(|_| self.list.quotes);
        match run {
            _ if !inside => Find::default(),
            Some(h) => Find::new(&h.query().content),
            None => Find::new(&self.list_words()),
        }
    }

    /// Nothing to preview: the pane goes empty, and what is still being read is not waited for.
    fn drop_preview(&mut self) {
        self.want_preview(None);
        self.show(None);
    }

    /// No pane is in sight, closed or its window minimized: let go of the previews kept for
    /// going back to a file, all but the one it comes back with.
    pub(crate) fn rest_previews(&self) -> Task<Message> {
        let gone = self.previews.let_go(self.shown.as_ref());
        if gone.is_empty() {
            return Task::none();
        }
        let dropping = move || {
            drop(gone);
            engine::ask_for_trim();
        };
        blocking(dropping, |()| ()).discard()
    }

    /// `ask` is what the pane waits for now, if anything; what was being read is not.
    fn want_preview(&mut self, ask: Option<&preview::Ask>) {
        self.preview_seq += 1;
        self.previews.want(self.preview_seq, ask);
        self.asking = None;
    }

    /// Show the preview `ask` wants, at once if it is at hand, else once it is read.
    pub(crate) fn read_preview(&mut self, ask: preview::Ask) -> Task<Message> {
        self.want_preview(Some(&ask));
        if let Some(p) = self.previews.cached(&ask) {
            self.show(Some(p));
            return Task::none();
        }
        self.asking = Some(ask.clone());
        let seq = self.preview_seq;
        Task::perform(self.previews.clone().read(ask, seq), move |p| {
            Message::Preview(seq, p)
        })
    }

    /// Something in `folder` went: where that is the folder previewed, list what it holds again.
    pub(crate) fn list_again(&mut self, folder: &Path) -> Task<Message> {
        self.previews.forget(folder);
        let shown = self.shown.as_ref().filter(|_| !self.standing.held);
        let Some(p) = shown.filter(|p| p.ask.path == folder) else {
            return Task::none();
        };
        let ask = p.ask.clone();
        self.read_preview(ask)
    }

    /// Draw the shown picture or PDF pages again when they have too few pixels for the pane:
    /// it was widened, or the window moved to a display with a larger scale. What is shown
    /// stays until then.
    pub fn sharpen_preview(&mut self) -> Task<Message> {
        let short = self.shown.as_ref().is_some_and(|p| {
            let want = p
                .ask
                .clone()
                .sized(self.pane_width(), self.scale.unwrap_or(1.0));
            want.px > p.ask.px
        });
        if short {
            self.load_preview()
        } else {
            Task::none()
        }
    }

    pub(crate) fn show(&mut self, p: Option<Arc<preview::Preview>>) {
        let of = |p: &Option<Arc<preview::Preview>>| {
            let ask = p.as_ref().map(|p| &p.ask)?;
            Some((ask.path.clone(), ask.find.clone()))
        };
        // Lines the last file showed are not to be read in this one, nor in the same one found by
        // other words, which starts where those are.
        if of(&self.shown) != of(&p) {
            self.preview_need = None;
        }
        // The same one again, as after each re-run while files change, is there already.
        if !matches!((&self.shown, &p), (Some(now), Some(p)) if Arc::ptr_eq(now, p)) {
            self.put_up(p);
        }
        match self.shown {
            Some(_) => self.stand(),
            None => self.unstand(),
        }
    }

    /// `p` is the preview the pane has now, with its Markdown.
    fn put_up(&mut self, p: Option<Arc<preview::Preview>>) {
        let markdown = |p: &Option<Arc<preview::Preview>>| match p.as_deref().map(|p| &p.body) {
            Some(preview::Body::Markdown(md)) => Some(md.clone()),
            _ => None,
        };
        let drawn = std::mem::take(&mut self.markdown);
        if let Some(md) = markdown(&self.shown) {
            md.put_back(drawn);
        }
        self.markdown = markdown(&p).map(|md| md.take()).unwrap_or_default();
        // Read again in part or in colour, the file still starts at its first match.
        let again = self.shown.as_ref().zip(p.as_ref()).is_some_and(|(a, b)| {
            let of = |p: &preview::Preview| (p.ask.path.clone(), p.ask.part, p.ask.find.clone());
            b.at.is_none() && of(a) == of(b)
        });
        if !again {
            self.preview_at = p.as_ref().and_then(|p| p.at);
        }
        self.shown = p;
    }

    /// Show or hide the preview pane, where there is one.
    pub(crate) fn toggle_preview(&mut self) -> Task<Message> {
        if !self.lists_files() {
            return Task::none();
        }
        let on = self.preview_on();
        self.preview = Some(!on);
        // Beside the list it slides; over it (a narrow window) it just shows.
        let now = self.tick();
        if !self.motion.pane.moving(now) {
            self.motion.pane = motion::Anim::new(on, motion::PANE);
        }
        if !self.narrow() && self.selected_item().is_some() {
            self.motion.pane.go(!on, now);
        } else {
            self.motion.pane = motion::Anim::new(!on, motion::PANE);
        }
        self.load_preview()
    }

    /// A preview, or more of the one shown.
    pub(crate) fn preview_came(
        &mut self,
        seq: u64,
        p: Option<Arc<preview::Preview>>,
    ) -> Task<Message> {
        if seq == self.preview_seq {
            self.asking = None;
            if p.is_some() {
                self.show(p);
            }
            // The view moved on while this window was read, or its colours are still
            // catching up: read again.
            let grey = matches!(
                self.shown.as_deref().map(|p| &p.body),
                Some(preview::Body::Lines(l)) if l.grey
            );
            if let Some((first, last)) = self.preview_need.take() {
                return self.update(Message::PreviewLines(first, last));
            }
            if grey {
                if let Some(p) = &self.shown {
                    let ask = p.ask.clone();
                    return self.read_preview(ask);
                }
            }
            // The pane widened, or its display changed, while the pages were drawn.
            return self.sharpen_preview();
        }
        Task::none()
    }

    /// Lines `first` to `last` of a long file, or those pages of a PDF, are in view.
    pub(crate) fn preview_lines(&mut self, first: usize, last: usize) -> Task<Message> {
        let Some(p) = self.shown.as_ref() else {
            return Task::none();
        };
        // On its way out, a file reads no further, unless it is gone back to.
        if self.asking.is_some() || self.standing.held {
            self.preview_need = Some((first, last));
            return Task::none();
        }
        let l = match &p.body {
            preview::Body::Lines(l) => l,
            preview::Body::Pages(pages) if !pages.has(first, last) => {
                let ask = p.ask.pages(first, last);
                return match ask == p.ask {
                    true => Task::none(),
                    false => self.read_preview(ask),
                };
            }
            _ => return Task::none(),
        };
        // The window centred on the view, starting on a multiple of 64 lines so that
        // small moves ask for the same one.
        let mid = (first + last) / 2;
        let from = mid.saturating_sub(preview::WINDOW / 2) / 64 * 64;
        let covered = l.has(first) && l.has(last) && !l.grey;
        if covered && from == l.start {
            return Task::none();
        }
        let ask = p.ask.window(from);
        self.read_preview(ask)
    }

    /// Read more of what the preview cut off.
    pub(crate) fn preview_more(&mut self) -> Task<Message> {
        if let Some(p) = self
            .shown
            .as_ref()
            .filter(|p| p.more && self.asking.is_none() && !self.standing.held)
        {
            let ask = p.ask.deeper();
            return self.read_preview(ask);
        }
        Task::none()
    }

    /// Show sheet `i` of a spreadsheet.
    pub(crate) fn preview_sheet(&mut self, i: usize) -> Task<Message> {
        let shown = self.shown.as_ref().filter(|_| !self.standing.held);
        if let Some(p) = shown.filter(|p| p.ask.part != Some(i)) {
            let ask = preview::Ask {
                part: Some(i),
                depth: preview::FIRST_DEPTH,
                ..p.ask.clone()
            };
            return self.read_preview(ask);
        }
        Task::none()
    }

    /// Open a link of a Markdown preview.
    pub(crate) fn open_link(&mut self, url: String) -> Task<Message> {
        // Only web and mail links: a document must not start programs from a click.
        let lower = url.to_ascii_lowercase();
        if ["https://", "http://", "mailto:"]
            .iter()
            .any(|p| lower.starts_with(p))
        {
            return blocking(move || system::open_link(&url).ok(), |_| Message::Noop);
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    #[test]
    fn a_preview_is_read_once_there_is_a_pane_for_it() {
        let mut app = app();
        app.width = 1000.0;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::Move(2));
        assert!(app.asking.is_none(), "no pane shows it");
        let _ = app.update(Message::TogglePreview);
        assert!(app.asking.is_some());
        // The same for a window made wide enough.
        let mut app = self::app();
        app.width = 1000.0;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::Resized(Size::new(1400.0, 800.0)));
        assert!(app.asking.is_some());
    }

    /// A window over a folder of small text files, the first of them selected and shown in the
    /// pane, with the previews of all of them read.
    fn read_all(names: &[&str]) -> (App, testkit::TempDir) {
        let dir = testkit::TempDir::new();
        let mut app = app();
        app.width = 1400.0;
        let rows = names.iter().map(|n| {
            let f = dir.join(n);
            std::fs::write(&f, format!("# {n}\n")).unwrap();
            row(&f.to_string_lossy())
        });
        let rows: Vec<Row> = rows.collect();
        let _ = app.update(page(&app, 0, rows, false));
        for i in (0..names.len()).rev() {
            let task = app.update(Message::Select(i));
            run(&mut app, task);
            assert!(app.shown.is_some());
        }
        (app, dir)
    }

    /// How many previews the window holds beside the one shown.
    fn kept(app: &App) -> usize {
        app.previews.let_go(app.shown.as_ref()).len()
    }

    #[test]
    fn a_pane_out_of_sight_lets_the_previews_go_but_for_the_one_it_comes_back_with() {
        let names = ["a.md", "b.md", "c.txt"];
        let (app, _dir) = read_all(&names);
        assert_eq!(kept(&app), 2);
        // Closed, minimized, and too narrow for a pane.
        for out_of_sight in [
            Message::TogglePreview,
            Message::Resized(Size::ZERO),
            Message::Resized(Size::new(900.0, 700.0)),
        ] {
            let (mut app, _dir) = read_all(&names);
            let shown = app.shown.clone().unwrap();
            let _ = app.update(out_of_sight);
            assert_eq!(kept(&app), 0);
            // The one shown is still there, drawn as before.
            assert!(Arc::ptr_eq(app.shown.as_ref().unwrap(), &shown));
            assert_eq!(app.markdown.len(), 1);
        }
        // With the pane closed, the selection moves on from it: that one goes as well.
        let (mut app, _dir) = read_all(&names);
        let _ = app.update(Message::TogglePreview);
        let _ = app.update(Message::Select(1));
        assert!(app.shown.is_none());
        assert!(app.previews.let_go(None).is_empty());
    }

    #[test]
    fn markdown_gone_back_to_is_drawn_again() {
        let (mut app, _dir) = read_all(&["a.md", "b.md", "c.txt"]);
        for i in [1, 0, 2, 0, 1] {
            let _ = app.update(Message::Select(i));
            assert!(app.asking.is_none(), "from the cache");
            assert_eq!(app.markdown.len(), usize::from(i < 2));
        }
    }

    /// The name of the entry the pane shows, and of the file whose preview it has.
    fn in_pane(app: &App) -> (Option<&str>, Option<&str>) {
        let read = app.shown.as_ref().and_then(|p| p.ask.path.file_name());
        let item = app.pane_item().map(|i| i.row.name.as_str());
        (item, read.and_then(|n| n.to_str()))
    }

    /// `read_all`, but only the first file is.
    fn read_first(names: &[&str]) -> (App, testkit::TempDir) {
        let (app, dir) = read_all(names);
        let _ = app.previews.let_go(app.shown.as_ref());
        (app, dir)
    }

    #[test]
    fn the_pane_keeps_an_entry_whole_until_the_next_one_is_read() {
        let (mut app, _dir) = read_first(&["a.md", "b.md", "c.txt"]);
        // Past b, whose preview is given up, to c.
        let gone = app.update(Message::Select(1));
        let task = app.update(Message::Select(2));
        assert_eq!(in_pane(&app), (Some("a.md"), Some("a.md")));
        assert!(!app.pane_waits());
        assert_eq!(app.selected_item().unwrap().row.name, "c.txt");
        // The end of the hold comes after the preview did, and changes nothing.
        run(&mut app, task);
        run(&mut app, gone);
        assert_eq!(in_pane(&app), (Some("c.txt"), Some("c.txt")));
    }

    #[test]
    fn a_file_slow_to_read_takes_the_pane_without_its_preview() {
        let (mut app, _dir) = read_first(&["a.md", "b.md", "c.txt", "d.md"]);
        let _ = app.update(Message::Select(1));
        let hold = app.standing.hold;
        let _ = app.update(Message::PaneWaited(hold));
        assert_eq!(in_pane(&app), (Some("b.md"), None));
        assert!(app.pane_waits());
        // From here on the pane is at each file at once, until one is read.
        let _ = app.update(Message::Select(2));
        assert_eq!(in_pane(&app), (Some("c.txt"), None));
        let task = app.update(Message::Select(3));
        run(&mut app, task);
        assert_eq!(in_pane(&app), (Some("d.md"), Some("d.md")));
        // An earlier hold's end does not cut the next one short.
        let _ = app.previews.let_go(app.shown.as_ref());
        let _ = app.update(Message::Select(1));
        let _ = app.update(Message::PaneWaited(hold));
        assert_eq!(in_pane(&app), (Some("d.md"), Some("d.md")));
    }

    #[test]
    fn a_file_gone_back_to_before_the_next_was_read_stays() {
        let (mut app, _dir) = read_first(&["a.md", "b.md"]);
        let task = app.update(Message::Select(1));
        let _ = app.update(Message::Select(0));
        assert!(app.asking.is_none() && !app.standing.held);
        run(&mut app, task);
        assert_eq!(in_pane(&app), (Some("a.md"), Some("a.md")));
        assert_eq!(app.markdown.len(), 1);
    }

    /// What a file on its way out asks for is not read in the next one.
    #[test]
    fn a_file_on_its_way_out_reads_no_further() {
        let (mut app, _dir) = read_first(&["a.txt", "b.txt"]);
        app.preview_need = Some((3000, 3040));
        let task = app.update(Message::Select(1));
        let asked = app.asking.clone();
        for more in [
            Message::PreviewLines(3000, 3040),
            Message::PreviewMore,
            Message::PreviewSheet(1),
        ] {
            let _ = app.update(more);
        }
        assert_eq!(app.asking, asked);
        run(&mut app, task);
        assert!(app.preview_need.is_none());
        assert_eq!(in_pane(&app), (Some("b.txt"), Some("b.txt")));
    }

    /// A long file left as it was scrolled, before its lines there were read, and gone back to:
    /// they are read after all.
    #[test]
    fn a_file_gone_back_to_reads_the_lines_it_was_scrolled_to() {
        for scrolled_late in [false, true] {
            let (mut app, dir) = read_first(&["a.txt", "b.txt"]);
            std::fs::write(dir.join("a.txt"), "words\n".repeat(9_000)).unwrap();
            let _ = app.previews.let_go(None);
            app.show(None);
            let task = app.load_preview();
            run(&mut app, task);
            let scroll = Message::PreviewLines(6000, 6040);
            if !scrolled_late {
                let _ = app.update(scroll.clone());
                assert!(app.asking.is_some());
            }
            let _ = app.update(Message::Select(1));
            if scrolled_late {
                let _ = app.update(scroll);
            }
            let task = app.update(Message::Select(0));
            run(&mut app, task);
            let Some(preview::Body::Lines(l)) = app.shown.as_deref().map(|p| &p.body) else {
                panic!("no lines");
            };
            assert!(
                l.has(6000) && l.has(6040),
                "{scrolled_late}: from {}",
                l.start
            );
        }
    }

    /// Typing goes on from the entry the pane shows to what is found, not by way of others: not
    /// the row now first of the last search, nor an entry from before.
    #[test]
    fn typing_goes_from_entry_to_entry() {
        let (mut app, _dir) = read_first(&["a.md", "b.md", "c.txt"]);
        let rows: Vec<Row> = (0..3)
            .map(|i| app.list.get(i).unwrap().row.clone())
            .collect();
        let task = app.update(Message::Select(2));
        run(&mut app, task);
        let _ = app.update(Message::QueryChanged("b".into()));
        assert_eq!(app.selected_item().unwrap().row.name, "a.md");
        assert_eq!(in_pane(&app), (Some("c.txt"), Some("c.txt")));
        let task = app.update(page(&app, 0, rows[1..2].to_vec(), false));
        run(&mut app, task);
        assert_eq!(in_pane(&app), (Some("b.md"), Some("b.md")));
    }

    /// What comes before the new rows does not bring the pane to the last search's first.
    #[test]
    fn the_pane_waits_for_the_rows_of_a_search() {
        let (mut app, _dir) = read_all(&["a.md", "b.md", "c.txt"]);
        let _ = app.update(Message::Select(2));
        let _ = app.update(Message::QueryChanged("b".into()));
        let (seq, hits) = (app.seq, Vec::new());
        let _ = app.update(Message::TopHits { seq, hits });
        assert_eq!(in_pane(&app), (Some("c.txt"), Some("c.txt")));
        // A long search: the list has the last one's rows meanwhile, and the first is selected.
        let hold = app.standing.hold;
        let _ = app.update(Message::PaneWaited(hold));
        assert_eq!(in_pane(&app), (Some("a.md"), Some("a.md")));
    }

    /// The first row stays in the pane through a long search, and a query that cannot run.
    #[test]
    fn the_pane_stays_by_the_row_that_stays_selected() {
        for query in ["b", "report |"] {
            let (mut app, _dir) = read_first(&["a.md", "b.md"]);
            let _ = app.update(Message::QueryChanged(query.into()));
            assert_eq!(app.run.error.is_some(), query != "b");
            let hold = app.standing.hold;
            let _ = app.update(Message::PaneWaited(hold));
            assert_eq!(in_pane(&app), (Some("a.md"), Some("a.md")), "{query}");
            assert!(app.asking.is_none() && !app.standing.held);
        }
    }

    #[test]
    fn a_preview_that_comes_as_one_types_is_not_put_under_another_name() {
        let (mut app, _dir) = read_first(&["a.md", "b.md", "c.txt"]);
        let rows = vec![app.list.get(0).unwrap().row.clone()];
        app.show(None);
        let late = app.update(Message::Select(2));
        assert!(app.asking.as_ref().unwrap().path.ends_with("c.txt"));
        let _ = app.update(Message::QueryChanged("a".into()));
        assert_eq!(app.selected_item().unwrap().row.name, "a.md");
        run(&mut app, late);
        assert!(app.standing.item.is_none());
        // The same entry found again never leaves.
        let task = app.update(page(&app, 0, rows, false));
        run(&mut app, task);
        assert_eq!(in_pane(&app), (Some("a.md"), Some("a.md")));
        let _ = app.update(Message::QueryChanged("a.".into()));
        assert_eq!(in_pane(&app), (Some("a.md"), Some("a.md")));
    }

    /// Far down a long list the row itself is still to be fetched.
    #[test]
    fn the_pane_stays_while_the_entry_itself_is_read() {
        let (mut app, _dir) = read_first(&["a.md", "b.md"]);
        app.list.set_total(2 * list::PAGE);
        let _ = app.update(Message::Select(list::PAGE + 5));
        assert!(app.selected_item().is_none() && app.entry_to_come());
        assert_eq!(in_pane(&app), (Some("a.md"), Some("a.md")));
        let hold = app.standing.hold;
        let _ = app.update(Message::PaneWaited(hold));
        assert_eq!(in_pane(&app), (None, None));
    }

    /// A phone's page opens on the entry that was tapped, not on the last one.
    #[test]
    fn a_page_never_shows_the_entry_before() {
        let (mut app, _dir) = read_first(&["a.md", "b.md"]);
        app.width = 400.0;
        app.page = true;
        let _ = app.update(Message::Select(0));
        let _ = app.update(Message::Select(1));
        assert_eq!(in_pane(&app), (Some("b.md"), None));
    }

    /// The deepest Markdown shown is laid out, drawn and dropped on a stack of the size the
    /// window's thread has on Windows, with room to spare: 1,000 levels took all of it.
    #[test]
    fn the_deepest_markdown_fits_on_the_window_threads_stack() {
        let dir = testkit::TempDir::new();
        let f = dir.join("a.md");
        // A list in a quote in a list: each level a few widgets.
        std::fs::write(&f, format!("{}end\n", "> - ".repeat(25))).unwrap();
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let mut app = app();
                app.width = 1400.0;
                let task = app.update(page(&app, 0, vec![row(&f.to_string_lossy())], false));
                run(&mut app, task);
                assert_eq!(app.markdown.len(), 1);
                crate::view::testing::painted(&mut app, 1400.0, 800.0);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
