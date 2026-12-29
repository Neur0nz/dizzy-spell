//! What fits: the parts the window shows at its size, on a phone and on a computer.

use crate::*;

impl App {
    /// The summon window's height for what it shows: the query line, its rows (or the first
    /// view's lines, or the empty state) and the bar, between `SUMMON_MIN` and the full
    /// `shell::SUMMON` height, so a search with a few matches is a small window, as launchers
    /// are. The list scrolls past the maximum, and never short of it: a last line cut by a few
    /// pixels, with a scrollbar for them, looks broken. An open menu (actions, order, filters)
    /// gets the full height: it is laid out in the window, and a small one would squeeze it to a
    /// few entries (`view::menu_list_room`). So does the preview, which a search with one match
    /// would leave a strip, and the window keeps it while the selection passes lines that have
    /// none. While a part of the table is dragged it stays as it is: what is
    /// dragged must not move under the pointer.
    pub fn summon_height(&self) -> f32 {
        if self.drag.is_some() {
            return self.height;
        }
        if let Some(rows) = self.procs.as_ref().filter(|_| self.menu.is_none()) {
            let Some(rows) = rows.content_height() else {
                // As tall as it is until the programs are read.
                return self.height;
            };
            let around = view::results_top(self) + bar::height(self) + view::SUMMON_EDGE;
            return (around + rows)
                .clamp(SUMMON_MIN, shell::SUMMON.height)
                .round();
        }
        let previews = match self.home() {
            true => (self.home_entries().iter()).any(|h| matches!(h, Home::Opened(_))),
            false => !self.no_search() && (!self.list.is_empty() || !self.top.is_empty()),
        };
        if self.menu.is_some() || (previews && self.narrow() && self.preview_on()) {
            return shell::SUMMON.height;
        }
        let rows = if self.home() {
            view::home_height(self)
        } else if self.waiting() && self.list.is_blank() && self.top.is_empty() {
            // The first key after the first view: as tall as it is until its rows come, rather
            // than short for a frame.
            return self.height;
        } else if self.leads() && self.list.row_count() == 0 && self.top.is_empty() {
            // Under the answer, that no file matches; under a command, where it runs.
            view::lead_height(self) + tokens::ROW
        } else if self.list.row_count() == 0 && self.top.is_empty() {
            // The empty state's two lines and its margins.
            3.0 * tokens::ROW
        } else if view::over_empty(self) {
            view::above_list(self) - view::heading_height() + 3.0 * tokens::ROW
        } else {
            view::above_list(self) + self.list.rows_height() as f32
        };
        // The header is part of what is around the rows.
        let under = view::slow_height(self) + bar::height(self) + view::SUMMON_EDGE;
        let around = view::results_top(self) + under;
        (around + rows)
            .clamp(SUMMON_MIN, shell::SUMMON.height)
            .round()
    }

    /// The pane's width for a window this wide: what the person set, or what a list
    /// with plenty of room leaves over, kept in bounds.
    pub fn pane_width(&self) -> f32 {
        let most = (self.width - 360.0).min(self.width * 0.7);
        let own = || (self.width - view::list_plenty(self)).max(tokens::PANE);
        let width = self.pane_width.unwrap_or_else(own);
        width.min(most).max(tokens::PANE_MIN)
    }

    /// How much of the window the pane takes beside the list; none under `NARROW`, where it lies
    /// over the list. Ctrl+I slides it open or shut: its content keeps its width and the edge
    /// uncovers it. A search with nothing selected (no match, or only close ones) keeps its empty
    /// pane beside the list, so the layout does not jump as matches come and go; the first view
    /// has none.
    pub fn pane_beside(&self) -> Option<f32> {
        if self.narrow() || !self.lists_files() {
            return None;
        }
        let sliding = self.motion.pane.moving(self.now);
        let on = (self.preview_on() || sliding) && (self.pane_item().is_some() || !self.home());
        on.then(|| match sliding {
            true => (self.pane_width() * self.motion.pane.at(self.now)).round(),
            false => self.pane_width(),
        })
    }

    /// Whether the pane lies over the list, or is a page in its place.
    pub fn pane_over(&self) -> bool {
        self.narrow() && self.preview_on() && self.pane_item().is_some()
    }

    /// Whether the bottom bar has the actions of the entry the preview shows: on a phone, whose
    /// pane needs its height for the preview. Under a page they are all it has, as the status and
    /// the order are about nothing in sight then.
    pub fn entry_bar(&self) -> bool {
        self.phone() && self.pane_over() && !self.short()
    }

    /// The width the results have: beside the pane, or up to where it lies over the list. (Behind
    /// a page they are as wide as the window, to be there as it goes.)
    pub fn list_width(&self) -> f32 {
        let pane = if self.pane_over() && !self.paged() {
            view::float_width(self)
        } else {
            self.pane_beside().unwrap_or(0.0)
        };
        self.width - pane
    }

    /// The top hits that show over the list: as many as leave it room for a few rows
    /// (`LIST_LEAST`), but one at least. Rows made high for photos would else fill a low window
    /// with them. Apps and pages of the settings, which are in no list below, show as far as the window has room. The soft
    /// keyboard takes none away: the list would move as it comes and goes. Nor does the window
    /// as it is made lower or higher with a mouse, a row at a time, until the next search
    /// (`top_window`): each would move the list up or down. They scroll with it, so none of it
    /// is out of reach. Only a higher window shows more, of the apps that were cut off.
    pub(crate) fn top_hits(&self) -> &[TopItem] {
        let row = if system::touch() {
            self.touch_row()
        } else {
            self.list.row
        };
        // The summon window may still grow to its full height (`summon_height`).
        let window = if self.summon {
            shell::SUMMON.height
        } else {
            // A phone turned on its side has another window at once.
            let first = self.top_window.filter(|_| !system::touch());
            first.unwrap_or(self.window_height)
        };
        let over = view::results_top(self) + view::lead_height(self);
        let around = over + bar::height(self) + 2.0 * tokens::LIST_PAD;
        // Large text has taller headings.
        let headings = TOP_HEADINGS.max(2.0 * view::heading_height());
        let rows = |window: f32| ((window - around - headings) / row).max(0.0) as usize;
        // Top hits may stand before them.
        let last = self.top.iter().rposition(|t| t.of != Top::Hit);
        let apps = last.map_or(0, |k| k + 1);
        let apps = apps.min(rows(window.max(self.window_height)));
        let most = rows(window).saturating_sub(LIST_LEAST).max(apps).max(1);
        &self.top[..self.top.len().min(most)]
    }

    /// The selection does not stay on a top hit that no longer shows: the last that does has it.
    /// This follows every message, as `fit_list` does.
    pub(crate) fn fit_top(&mut self) -> Option<Task<Message>> {
        let last = self.top_hits().len().checked_sub(1)?;
        self.top_at.filter(|&k| k > last)?;
        self.set_top_at(Some(last));
        Some(self.load_preview())
    }

    /// The window's whole size, as its last `Resized` said it: the page's room and the soft
    /// keyboard's under it. Kept as it came, not added up again from the two, which in
    /// floating point need not give the same size back (nor does it once the keyboard is
    /// taller than the window, in split screen): `shell`'s size checks would then take every
    /// frame for a resize.
    ///
    /// Nothing while minimized, so that the size it comes back with is news to those checks.
    pub fn window_size(&self) -> Size {
        if self.away {
            return Size::ZERO;
        }
        Size::new(self.width, self.window_height)
    }

    /// Whether the window is too short for its bars and a few rows: a phone on its side with
    /// the soft keyboard up. On a touch screen it then keeps the query and the rows, one line
    /// each, and leaves out the bottom bar and the line above the query until the keyboard
    /// goes. A desktop window keeps its layout at any height.
    pub fn short(&self) -> bool {
        system::touch() && self.height > 0.0 && self.height < view::SHORT_BELOW
    }

    /// The height of every result row on a touch screen (`List::touch_row`): a one-line
    /// row in a short window, else name over folder, as high as the person wants it for photos.
    pub fn touch_row(&self) -> f32 {
        let more = if self.table.large {
            tokens::TOUCH_ROW_MORE
        } else {
            0.0
        };
        if self.short() {
            view::short_row()
        } else {
            tokens::sizes().row_tall + more
        }
    }

    /// Whether the window is narrow: the preview then lies over the list, and a touch screen has a
    /// phone's rows (`phone`).
    pub fn narrow(&self) -> bool {
        self.width < tokens::NARROW
    }

    /// Whether the results are a phone's: a name over its folder and what else the person chose,
    /// for want of room for the table's columns. A tablet has those.
    pub fn phone(&self) -> bool {
        system::touch() && self.narrow()
    }

    /// Whether the preview pane shows: in a paged window, while its page is open. Never beside a
    /// list of other things than files.
    pub fn preview_on(&self) -> bool {
        if !self.lists_files() {
            return false;
        }
        if self.paged() {
            return self.page;
        }
        self.preview.unwrap_or(self.width >= tokens::PREVIEW_FROM)
    }

    /// Whether the window is too narrow, a phone's, for any of the list beside the pane: the
    /// preview is then a page of its own in place of the list, shown for one entry at a time.
    pub fn paged(&self) -> bool {
        self.width < tokens::PANE + view::FLOAT_LIST_MIN
    }

    /// Whether the selected row, top hit or first-view line is marked. With a mouse and
    /// keyboard always: Enter and the arrows act on it. On a touch screen a selection nobody
    /// made is invisible state (the first row is selected as results come), and a tap opens
    /// the entry anyway: it is marked only while the preview shows it (the pane beside the
    /// list, or a phone's preview page).
    /// After the arrows moved it (`keyed`), it is marked too.
    pub fn shows_selection(&self) -> bool {
        !system::touch() || self.keyed || self.page_shown() || (!self.paged() && self.preview_on())
    }

    /// Whether the preview shows as a page in place of the list just now.
    pub fn page_shown(&self) -> bool {
        self.paged() && self.page && self.selected_item().is_some()
    }

    /// A tap on an entry on a phone (a touch screen, paged) shows its preview as a page. The
    /// page covers the row, so the next tap on it, once the list is back, is no double tap.
    /// Wider (a tablet, a phone on its side) a tap shows the preview pane when it is hidden,
    /// as it is by default under the desktop's `PREVIEW_FROM`: else a tap only selected, and
    /// a touch screen had no way to the preview. Its close button hides it again.
    pub(crate) fn tap_shows_page(&mut self) -> Task<Message> {
        if !system::touch() {
            return Task::none();
        }
        if self.paged() {
            self.page = true;
            self.back = None;
            self.last_click = None;
        } else if !self.preview_on() {
            self.preview = Some(true);
            self.motion.pane = motion::Anim::new(true, motion::PANE);
            self.last_click = None;
        }
        self.load_preview()
    }

    /// The window has another size.
    pub(crate) fn resized(&mut self, size: Size) -> Task<Message> {
        // Minimized (Windows): laid out as it was once it comes back.
        self.away = size.width <= 0.0 && size.height <= 0.0;
        if self.away {
            return self.rest_previews();
        }
        self.width = size.width;
        self.window_height = size.height;
        self.height = (size.height - self.keyboard).max(0.0);
        // Turned on its side mid-swipe, the page is gone; it would come back drawn
        // aside.
        if !self.paged() {
            self.back = None;
        }
        self.list.touch_row = self.touch_row();
        self.fit_list();
        self.list.scroll_by(0.0);
        // A phone's keyboard came up (the page shrinks to the room above it): keep
        // the Settings field being typed in above it.
        if self.settings_open && system::touch() {
            return settings::reveal_focused();
        }
        // Too narrow now for the pane that was.
        if !(self.preview_on() || self.paged()) {
            return self.rest_previews();
        }
        // Wide enough now for a pane that was not shown.
        if self.shown.is_none() {
            return self.load_preview();
        }
        if !self.pane_held() {
            self.stand();
        }
        self.sharpen_preview()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    /// A picture of a phone's window with large text, for a look. Run: `SHOT=/tmp/phone.ppm
    /// SHOT_TEXT=2 cargo test -p dizzy-ui --lib -- --ignored phone_text_shot` (`SHOT_SIZE=w,h`
    /// for another window: `840,135` is a phone on its side with the keyboard up; `SHOT_VIEW=page`
    /// or `home` for a file's preview, with a message over it, or for the first view).
    #[test]
    #[ignore]
    fn phone_text_shot() {
        system::set_touch_for_test(true);
        let scale = std::env::var("SHOT_TEXT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1.0);
        system::set_text_scale_for_test(scale);
        let (w, h) = std::env::var("SHOT_SIZE")
            .ok()
            .and_then(|s| {
                let (w, h) = s.split_once(',')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            })
            .unwrap_or((411.0, 800.0));
        let mut app = app();
        app.list.touch = true;
        let _ = app.update(Message::Resized(iced::Size::new(w, h)));
        let names = [
            "/home/ada/Documents/boarding-pass-TLV-LHR.pdf",
            "/home/ada/Documents/invoice-2026-03.pdf",
            "/home/ada/Documents/Lease agreement 2026.pdf",
            "/home/ada/Documents/Taxes 2026/form-106.pdf",
            "/home/ada/Download/bank-statement-nov.pdf",
            "/home/ada/Download/Very long file name for testing truncation v3.pdf",
            "/home/ada/Download/\u{5d7}\u{5e9}\u{5d1}\u{5d5}\u{5e0}\u{5d9}\u{5d5}\u{5ea} \u{5de}\u{5e8}\u{5e5}.pdf",
        ];
        let shown = std::env::var("SHOT_VIEW").unwrap_or_default();
        if shown == "home" {
            app.first.suggested = names
                .iter()
                .take(3)
                .map(|n| crate::store::Opened {
                    path: n.into(),
                    at: 1_780_000_000,
                    is_dir: false,
                    latest: false,
                })
                .collect();
        } else {
            app.line.text = "pdf".into();
            let _ = app.update(page(&app, 0, names.iter().map(|n| row(n)).collect(), false));
        }
        if shown == "page" {
            app.page = true;
            app.notice = Some("Could not open it: no app on this phone opens PDF files".into());
        }
        crate::view::testing::shot(&mut app, w, h, "/tmp/phone.ppm");
    }

    #[test]
    fn the_first_layout_uses_the_size_the_window_opened_at() {
        let mut app = app();
        let opened = Event::Window(window::Event::Opened {
            position: None,
            size: Size::new(700.0, 500.0),
        });
        let msg = on_event(opened, event::Status::Ignored, window::Id::unique());
        let _ = app.update(msg.expect("the opening size is followed"));
        assert_eq!(app.width, 700.0);
        assert!(app.narrow());
    }

    #[test]
    fn the_summon_window_has_room_for_its_rows_at_their_height() {
        let mut app = app();
        app.summon = true;
        app.width = shell::SUMMON.width;
        app.line.text = "r".into();
        let _ = app.update(page(&app, 0, rows(5), false));
        // The header and five rows between the query line and the bar.
        for (h, height) in [(28.0, 288.0), (36.0, 328.0), (56.0, 428.0)] {
            app.list.set_row(h);
            assert_eq!(app.summon_height(), height, "{h}");
        }
        app.list.set_row(36.0);
        app.table.summon.header = false;
        assert_eq!(app.summon_height(), 328.0 - tokens::HEADER);
        // Too narrow for the folder, which stands under the selected row's name.
        app.width = 500.0;
        app.fit_list();
        let tall = tokens::ROW_TALL - 36.0;
        assert_eq!(app.summon_height(), 328.0 - tokens::HEADER + tall);
        app.width = shell::SUMMON.width;
        let _ = app.update(top_hits(&app, &["/r/top"]));
        let top = 36.0 + 2.0 * (tokens::line(tokens::CAPTION) + 8.0);
        assert_eq!(app.summon_height(), 328.0 - tokens::HEADER + top);
    }

    /// The selection may be on a line with nothing to preview, or on one still being read: the
    /// window does not go down and up again as it passes.
    #[test]
    fn the_summon_window_keeps_its_height_as_the_selection_moves_under_a_preview() {
        let mut app = app();
        (app.summon, app.width) = (true, shell::SUMMON.width);
        app.line.text = "r".into();
        let _ = app.update(page(&app, 0, rows(3), false));
        app.list.set_offer(true);
        let small = app.summon_height();
        app.preview = Some(true);
        for line in 0..4 {
            app.list.select(line);
            assert_eq!(app.selected_item().is_some(), line < 3);
            assert_eq!(app.summon_height(), shell::SUMMON.height, "{line}");
        }
        app.preview = Some(false);
        assert_eq!(app.summon_height(), small);

        // The first view: with entries to preview it is as high, read or not.
        app.line.text.clear();
        app.first.saved = crate::store::default_saved();
        app.preview = Some(true);
        assert!(app.home() && app.summon_height() < shell::SUMMON.height);
        app.first.suggested = vec![crate::store::Opened {
            path: "/r/plan.txt".into(),
            at: 0,
            is_dir: false,
            latest: false,
        }];
        assert!(app.selected_item().is_none());
        assert_eq!(app.summon_height(), shell::SUMMON.height);
    }

    #[test]
    fn top_hits_leave_the_list_room_however_high_the_rows() {
        let paths = ["/r/a", "/r/b", "/r/c", "/r/d", "/r/e"];
        let found = |summon: bool| {
            let mut app = app();
            (app.summon, app.width) = (summon, shell::SUMMON.width);
            app.line.text = "r".into();
            let _ = app.update(page(&app, 0, rows(40), false));
            let _ = app.update(top_hits(&app, &paths));
            app
        };
        for (summon, height, shown) in [
            (true, 28.0, 5),
            (true, 36.0, 4),
            (true, 44.0, 2),
            (true, 56.0, 1),
            (true, 72.0, 1),
            // 800 high.
            (false, 28.0, 5),
            (false, 56.0, 5),
            (false, 72.0, 5),
        ] {
            let mut app = found(summon);
            let _ = app.update(Message::Table(Change::Rows(height)));
            assert_eq!(app.top_hits().len(), shown, "{summon}, {height}");
            let above = view::results_top(&app) + shown as f32 * height + TOP_HEADINGS;
            let window = if summon { 460.0 } else { 800.0 };
            let left = window - above - bar::height(&app);
            assert!(left > 2.0 * height, "{summon}, {height}: {left}");
        }
        // The keys go from the last that shows to the list, and the selection is never on one
        // that does not.
        let mut app = found(true);
        app.set_top_at(Some(3));
        let _ = app.update(Message::Table(Change::Rows(44.0)));
        assert_eq!(app.top_at, Some(1));
        let _ = app.update(Message::Move(1));
        assert_eq!((app.top_at, app.list.selected), (None, 0));
        let _ = app.update(Message::Move(-1));
        assert_eq!(app.top_at, Some(1));
        // An app is nowhere else.
        let mut apps = found(true);
        for top in &mut apps.top[..3] {
            top.of = Top::App;
        }
        let _ = apps.update(Message::Table(Change::Rows(56.0)));
        assert_eq!(apps.top_hits().len(), 3);
        // Nor is a page of the settings, which a file picked for the words stands before.
        for (top, of) in apps.top.iter_mut().zip([Top::Hit, Top::Page, Top::Hit]) {
            top.of = of;
        }
        assert_eq!(apps.top_hits().len(), 2);
        // Lower again, they are all back.
        let _ = app.update(Message::Table(Change::Rows(28.0)));
        assert_eq!((app.top_hits().len(), app.top_at), (5, Some(1)));
    }

    #[test]
    fn a_pane_over_the_list_covers_none_of_its_columns() {
        let mut app = app();
        app.width = crate::shell::SUMMON.width;
        app.line.text = "r".into();
        let _ = app.update(page(&app, 0, rows(5), false));
        let of = |app: &App| -> Vec<Column> {
            let cells = app.table_now().cells;
            cells.iter().map(|c| c.column).collect()
        };
        assert_eq!(of(&app).len(), 4);
        let _ = app.update(Message::Key(Press::CtrlI));
        assert!(app.pane_over());
        assert_eq!(app.list_width(), 420.0);
        assert_eq!(of(&app), [Column::Name, Column::Modified]);
        // Nor its scrollbar.
        app.list.set_total(200);
        assert!(app.pane_over());
        let mut live = crate::view::testing::Live::new(app);
        live.go(150.0, 300.0);
        live.go(150.0, 301.0);
        let sent = live.go(416.0, 300.0);
        let over = |m: &Message| matches!(m, Message::BarOver(true));
        assert!(live.app.list.thumb().is_some());
        assert!(sent.iter().any(over), "{sent:?}");
        let mut app = live.app;
        // A page takes the list's place, and leaves it as it was.
        app.width = 640.0;
        assert_eq!(app.list_width(), 640.0);
    }

    #[test]
    fn the_preview_follows_the_width_until_toggled() {
        let mut app = app();
        app.width = 1280.0;
        assert!(app.preview_on());
        app.width = 1000.0;
        assert!(!app.preview_on());
        let _ = app.update(Message::Key(Press::CtrlI));
        assert!(app.preview_on());
        app.width = 1600.0;
        let _ = app.update(Message::TogglePreview);
        assert!(!app.preview_on());
    }

    #[test]
    fn esc_closes_a_phones_preview_page_and_keeps_the_query() {
        let mut app = app();
        app.width = 400.0;
        app.list.height = 200.0;
        assert!(app.paged());
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(40), false));
        let _ = app.update(Message::Move(20));
        let scroll = app.list.scroll;
        assert!(scroll > 0.0);
        let _ = app.update(Message::Key(Press::CtrlI));
        assert!(app.page_shown());
        // Esc (Android's Back) goes back to the list: the query, the selection and the scroll
        // stay, and the next Esc clears the query as before.
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.page_shown() && !app.preview_on());
        assert_eq!(app.line.text, "r");
        assert_eq!(app.list.selected, 20);
        assert_eq!(app.list.scroll, scroll);
        let _ = app.update(Message::Key(Press::Esc));
        assert_eq!(app.line.text, "");
        // The page is for one look: a new search shows its list.
        let _ = app.update(Message::Key(Press::CtrlI));
        assert!(app.page_shown());
        let _ = app.update(Message::QueryChanged("rr".into()));
        let _ = app.update(page(&app, 0, rows(3), false));
        assert!(!app.page_shown());
        // The setting for a wider window is as it was.
        assert_eq!(app.preview, None);
        app.width = 1000.0;
        assert!(!app.paged() && !app.preview_on());
    }

    #[test]
    fn the_back_gesture_draws_the_page_aside_until_back_closes_it() {
        use backswipe::Back;
        let mut app = app();
        app.width = 400.0;
        app.list.height = 200.0;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(5), false));
        let moving = |progress| {
            Message::BackSwipe(Back::Moving {
                progress,
                from_left: true,
            })
        };
        // The list has nothing to draw aside.
        let _ = app.update(moving(0.3));
        assert_eq!(app.back, None);
        let _ = app.update(Message::Key(Press::CtrlI));
        assert!(app.page_shown());
        let _ = app.update(moving(0.0));
        let _ = app.update(moving(0.4));
        assert_eq!(app.back, Some((0.4, true)));
        // Let go short: the page stands again.
        let _ = app.update(Message::BackSwipe(Back::Cancelled));
        assert_eq!(app.back, None);
        // Let go far enough: it stays aside until the Back key closes the page.
        let _ = app.update(moving(0.9));
        let _ = app.update(Message::BackSwipe(Back::Committed));
        assert_eq!(app.back, Some((0.9, true)));
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.page_shown());
        assert_eq!(app.back, None);
        // Shown again, it is whole.
        let _ = app.update(Message::Key(Press::CtrlI));
        assert!(app.page_shown() && app.back.is_none());
    }

    #[test]
    fn the_back_gesture_over_settings_leaves_the_page_under_them_whole() {
        use backswipe::Back;
        let mut app = app();
        app.width = 400.0;
        app.list.height = 200.0;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::Key(Press::CtrlI));
        let _ = app.update(Message::OpenSettings);
        // Settings show in place of the page, which stays set under them.
        assert!(app.settings_open);
        assert!(app.page_shown());
        assert!(app.menu.is_none());
        // Back closes the settings; the page under them was never drawn aside.
        let _ = app.update(Message::BackSwipe(Back::Moving {
            progress: 0.9,
            from_left: true,
        }));
        let _ = app.update(Message::BackSwipe(Back::Committed));
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.settings_open);
        assert!(app.page_shown());
        assert_eq!(app.back, None);
    }

    #[test]
    fn a_window_no_longer_paged_forgets_the_back_gesture() {
        use backswipe::Back;
        let mut app = app();
        app.width = 400.0;
        app.list.height = 200.0;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::Key(Press::CtrlI));
        let _ = app.update(Message::BackSwipe(Back::Moving {
            progress: 0.5,
            from_left: false,
        }));
        assert_eq!(app.back, Some((0.5, false)));
        // Turned on its side mid-swipe, with no word from the gesture; then back upright.
        let _ = app.update(Message::Resized(iced::Size::new(1200.0, 400.0)));
        assert!(!app.paged());
        let _ = app.update(Message::Resized(iced::Size::new(400.0, 800.0)));
        assert!(app.page_shown());
        assert_eq!(app.back, None);
    }

    #[test]
    fn the_soft_keyboard_takes_room_from_the_page_not_the_window() {
        system::set_touch_for_test(true);
        let mut app = app();
        // A phone on its side: 840 by 400 dp.
        let _ = app.update(Message::Resized(iced::Size::new(840.0, 400.0)));
        assert!(!app.short());
        let _ = app.update(Message::Keyboard(200.0));
        assert_eq!((app.height, app.keyboard), (200.0, 200.0));
        assert_eq!(app.window_size(), iced::Size::new(840.0, 400.0));
        assert!(app.short());
        // Turned upright with the keyboard up: the window's size is the whole screen's.
        let _ = app.update(Message::Resized(iced::Size::new(400.0, 840.0)));
        assert_eq!(app.height, 640.0);
        assert!(!app.short());
        let _ = app.update(Message::Keyboard(0.0));
        assert_eq!(app.height, 840.0);
        assert_eq!(app.window_size(), iced::Size::new(400.0, 840.0));
        // The window's size comes back as it was said, where taking the keyboard off and
        // putting it back again in floating point would not give it (nor once the keyboard
        // is taller than the window, in split screen).
        let (h, k) = (2044.0_f32 / 2.625, 700.0_f32 / 2.625);
        assert_ne!(
            (h - k) + k,
            h,
            "precondition: a size that does not add up again"
        );
        let _ = app.update(Message::Keyboard(k));
        let _ = app.update(Message::Resized(iced::Size::new(411.0, h)));
        assert_eq!(app.window_size(), iced::Size::new(411.0, h));
        let _ = app.update(Message::Keyboard(900.0));
        assert_eq!(app.height, 0.0);
        assert_eq!(app.window_size(), iced::Size::new(411.0, h));
        system::set_touch_for_test(false);
    }

    #[test]
    fn a_tap_on_a_phone_shows_the_rows_page() {
        system::set_touch_for_test(true);
        let mut app = app();
        app.width = 400.0;
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::Click(3));
        assert_eq!(app.list.selected, 3);
        assert!(app.page_shown());
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.page_shown());
        assert_eq!(app.list.selected, 3);
        // A tap on the selected row shows its page again, however soon: no double tap opens it.
        let _ = app.update(Message::Click(3));
        assert!(app.page_shown());
        // With a mouse, a click in the same window only selects.
        system::set_touch_for_test(false);
        let _ = app.update(Message::Key(Press::Esc));
        let _ = app.update(Message::Click(1));
        assert_eq!(app.list.selected, 1);
        assert!(!app.page_shown());
    }

    #[test]
    fn on_a_phone_no_row_is_marked_and_its_page_has_its_menu() {
        system::set_touch_for_test(true);
        let mut app = app();
        app.width = 400.0;
        let _ = app.update(page(&app, 0, rows(5), false));
        assert!(
            app.selected_item().is_some(),
            "the first row is selected, as with a mouse"
        );
        assert!(!app.shows_selection(), "but not marked");
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        let groups: Vec<Group> = app.shown_entries().iter().map(|e| e.group).collect();
        assert!(!groups.is_empty());
        assert!(
            groups
                .iter()
                .all(|g| matches!(*g, Group::Window | Group::View | Group::Settings)),
            "{groups:?}"
        );
        assert!(app
            .shown_entries()
            .iter()
            .any(|e| e.name == "Open settings"));
        // On the row's preview page the row is in sight, with a button for its menu.
        let _ = app.update(Message::CloseMenu);
        let _ = app.update(Message::Click(2));
        assert!(app.page_shown() && app.shows_selection());
        let _ = app.update(Message::OpenMenu(MenuKind::Item));
        assert!(app.shown_entries().iter().any(|e| e.group == Group::Open));
        // A keyboard's arrows mark what they move, until the next tap.
        let _ = app.update(Message::CloseMenu);
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.page_shown() && !app.shows_selection());
        let _ = app.update(Message::Key(Press::Down));
        assert!(app.shows_selection(), "keyed");
        let _ = app.update(Message::Click(4));
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.shows_selection(), "tapped");
        // With a mouse the selection is always marked.
        system::set_touch_for_test(false);
        let _ = app.update(Message::CloseMenu);
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.shows_selection());
    }

    #[test]
    fn a_tap_on_a_tablet_or_a_phone_on_its_side_shows_the_preview_pane() {
        system::set_touch_for_test(true);
        let mut app = app();
        // Too wide for a page, too narrow for the desktop's pane by default.
        app.width = 900.0;
        assert!(!app.paged() && !app.preview_on());
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::Click(2));
        assert_eq!(app.list.selected, 2);
        assert!(app.preview_on(), "the tap shows it");
        // Its close button hides it; the next tap shows it again.
        let _ = app.update(Message::TogglePreview);
        assert!(!app.preview_on());
        let _ = app.update(Message::Click(2));
        assert!(app.preview_on());
        // With a mouse, a click only selects.
        system::set_touch_for_test(false);
        let _ = app.update(Message::TogglePreview);
        let _ = app.update(Message::Click(4));
        assert_eq!(app.list.selected, 4);
        assert!(!app.preview_on());
    }

    #[test]
    fn past_a_list_with_plenty_the_window_s_room_goes_to_the_pane() {
        let mut app = app();
        let plenty = tokens::content_max() + 18.0;
        for (width, pane) in [(1250.0, tokens::PANE), (1900.0, 1900.0 - plenty)] {
            app.width = width;
            assert_eq!(app.pane_width(), pane);
        }
        // More columns have plenty with more, by what they need.
        app.table.columns.push(Column::Type);
        let more = (124.0 * tokens::table_unit()).round();
        assert_eq!(app.pane_width(), 1900.0 - plenty - more);
        app.pane_width = Some(500.0);
        assert_eq!(app.pane_width(), 500.0, "as the person set it");
    }

    #[test]
    fn the_table_fills_its_list_with_and_without_the_pane() {
        let mut app = app();
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::Click(2));
        app.width = 2560.0;
        if !app.preview_on() {
            let _ = app.update(Message::TogglePreview);
        }
        let end = |app: &App| {
            let last = *app.table_now().cells.last().expect("a cell");
            let lead = app.lead() + view::COL_GAP;
            (last.x + last.w) * tokens::table_unit() + lead + 2.0 * tokens::ROW_PAD
        };
        // The pane as wide as it starts, dragged narrow, and closed.
        app.pane_width = None;
        for (pane, on) in [(None, true), (Some(400.0), true), (None, false)] {
            app.pane_width = pane;
            if !on {
                let _ = app.update(Message::TogglePreview);
                app.motion.pane = motion::Anim::new(on, motion::PANE);
            }
            assert_eq!(app.pane_beside().is_some(), on);
            let (row, _) = view::row_width(app.list_width());
            let off = row - end(&app);
            // The room is whole in the table's own pixels.
            assert!((0.0..2.0).contains(&off), "{pane:?}, {on}: {off}");
        }
    }
}
