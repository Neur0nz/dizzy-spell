//! What the preview pane shows, and reading it.

use crate::found::Find;
use crate::*;

impl App {
    /// Whether the selected entry gets a preview read (a folder's is what it holds): not an
    /// app or an app's launcher (no file a person wants to read; in the first view, an opened
    /// app is its launcher). The pane shows their actions at once rather than waiting.
    pub fn previewable(&self) -> bool {
        let app = self.selected_top().is_some_and(|t| t.app);
        let home = self.home();
        self.selected_item().is_some_and(|i| {
            let r = &i.row;
            !app && !(home && engine::apps::is_launcher(&r.path))
        })
    }

    /// Read the selected entry's preview, unless it shows or is being read already, for a pane
    /// that shows one: on a phone (`paged`) also before the page does, so that a tap finds it
    /// ready. The disk space window has none.
    pub(crate) fn load_preview(&mut self) -> Task<Message> {
        if self.space.is_some() {
            return Task::none();
        }
        let row = self.selected_item().map(|i| &i.row);
        let Some(row) = row.filter(|_| self.previewable()) else {
            self.drop_preview();
            return Task::none();
        };
        let shown = self.shown.as_ref().filter(|p| p.ask.path == row.path);
        if !(self.preview_on() || self.paged()) {
            if shown.is_none() {
                self.drop_preview();
            }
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
        if shown.is_some_and(|p| p.ask == ask) || self.asking.as_ref() == Some(&ask) {
            return Task::none();
        }
        // Another file's lines never stand under this one's name.
        if shown.is_none() {
            self.show(None);
        }
        self.read_preview(ask)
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
        // The same one again, as after each re-run while files change.
        if let (Some(now), Some(p)) = (&self.shown, &p) {
            if Arc::ptr_eq(now, p) {
                return;
            }
        }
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

    /// Show or hide the preview pane.
    pub(crate) fn toggle_preview(&mut self) -> Task<Message> {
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
        if self.asking.is_some() {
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
            .filter(|p| p.more && self.asking.is_none())
        {
            let ask = p.ask.deeper();
            return self.read_preview(ask);
        }
        Task::none()
    }

    /// Show sheet `i` of a spreadsheet.
    pub(crate) fn preview_sheet(&mut self, i: usize) -> Task<Message> {
        if let Some(p) = self.shown.as_ref().filter(|p| p.ask.part != Some(i)) {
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
