//! The list of results: its rows as they come, the top hits above them, copies opened under a
//! row, and the selection.

use crate::*;

impl App {
    /// Show the other copies of the group at list row `i` under it, read off this thread, or
    /// hide them if that group's show. A copy's row stands for its group.
    pub(crate) fn toggle_copies(&mut self, i: usize) -> Task<Message> {
        let j = self.list.exact_index(i);
        if self.list.open_at() == Some(j) {
            self.list.close_copies();
            return Task::none();
        }
        let Some(h) = self.run.handle.clone() else {
            return Task::none();
        };
        // The group's row: `j` once the open group, if any, is closed.
        let row = if self.list.is_copy(i) {
            self.list.open_at().unwrap_or(i)
        } else {
            i
        };
        let Some(path) = self
            .list
            .get(row)
            .filter(|it| it.copies > 1)
            .map(|it| it.row.path.clone())
        else {
            return Task::none();
        };
        self.read_copies(h, j, path, false)
    }

    /// Read the other copies of the group at row `at` of the run, whose row has `path`, off
    /// this thread (`Message::Copies`).
    fn read_copies(&self, h: Arc<Handle>, at: usize, path: PathBuf, again: bool) -> Task<Message> {
        let (seq, words) = (self.seq, self.list_words());
        blocking(
            move || {
                let items = h
                    .copies(at)
                    .into_iter()
                    .skip(1)
                    .map(|row| Item::new(row, &words))
                    .collect();
                (path, items)
            },
            move |(path, items)| Message::Copies {
                seq,
                at,
                path,
                items,
                again,
            },
        )
    }

    /// Read the open group's copies again once a re-run has its row where it was: copies
    /// may have been trashed, moved or added since they were read (`List::stale_copies`).
    /// Once a run.
    pub(crate) fn reread_copies(&mut self) -> Task<Message> {
        let (Some(h), Some((at, path))) = (self.run.handle.clone(), self.list.stale_copies())
        else {
            return Task::none();
        };
        if self.copies_read == Some(self.seq) {
            return Task::none();
        }
        self.copies_read = Some(self.seq);
        self.read_copies(h, at, path, true)
    }

    /// Open or close the similar section, its arrow turning.
    pub(crate) fn toggle_section(&mut self) {
        let now = self.tick();
        if !self.motion.chevron.moving(now) {
            self.motion.chevron = motion::Anim::new(self.list.section_open(), motion::CHEVRON);
        }
        self.list.toggle_section();
        self.motion.chevron.go(self.list.section_open(), now);
    }

    /// The selected result; in the first view, the highlighted recent entry once it is read.
    pub fn selected_item(&self) -> Option<&Item> {
        if let Some(w) = &self.space {
            return w.selected_item();
        }
        if self.home() {
            let path = &self.home_opened()?.path;
            return self.home_item.as_ref().filter(|i| &i.row.path == path);
        }
        if self.on_lead() {
            return None;
        }
        match self.top_at.and_then(|k| self.top.get(k)) {
            Some(t) => Some(&t.item),
            None => self.list.selected_item(),
        }
    }

    /// Why the selected top hit is one, in words, for the footer.
    pub fn why_line(&self) -> Option<String> {
        self.selected_top().map(|t| {
            let why = t.why.describe(now());
            match (t.of, why.is_empty()) {
                (Top::App, true) => "An app from the system's menu".into(),
                (Top::App, false) => format!("App · {why}"),
                (Top::Page, true) => "A page of the system's settings".into(),
                (Top::Page, false) => format!("Setting · {why}"),
                // Said as why it is a top hit, so the line is not read as news.
                _ => match why.chars().next() {
                    Some(c) => format!("Top hit: {}{}", c.to_lowercase(), &why[c.len_utf8()..]),
                    None => why,
                },
            }
        })
    }

    /// The selected top hit, if the selection is on one.
    pub fn selected_top(&self) -> Option<&TopItem> {
        if self.home() || self.on_lead() {
            return None;
        }
        self.top_at.and_then(|k| self.top.get(k))
    }

    /// Put the selection on top hit `k`, or back in the results, whose selected row may be tall
    /// only while it is the selection.
    pub(crate) fn set_top_at(&mut self, k: Option<usize>) {
        self.top_at = k;
        if let Some(keep) = self.list.keep.as_mut().filter(|_| k.is_some()) {
            // Nor does a re-run on its way scroll along with the list's own.
            keep.shown = false;
        }
        self.fit_tall();
    }

    /// Leave out top hits that the results already show among their first rows: the same
    /// file twice, a row apart, says nothing. A top hit that was selected hands the selection
    /// to its row in the results. Apps and pages of the settings stay: they are not rows
    /// of the results.
    pub(crate) fn drop_echoed_top(&mut self) {
        let echoed = |s: &Self, t: &TopItem| {
            t.of == Top::Hit
                && (0..ECHO_ROWS).any(|i| {
                    s.list
                        .fresh(i)
                        .is_some_and(|r| r.row.path == t.item.row.path)
                })
        };
        if !self.top.iter().any(|t| echoed(self, t)) {
            return;
        }
        let was = self.selected_top().map(|t| t.item.row.path.clone());
        let keep: Vec<bool> = self.top.iter().map(|t| !echoed(self, t)).collect();
        let mut k = 0;
        self.top.retain(|_| {
            k += 1;
            keep[k - 1]
        });
        match was {
            Some(p) => match self.top.iter().position(|t| t.item.row.path == p) {
                Some(k) => self.set_top_at(Some(k)),
                None => {
                    self.set_top_at(None);
                    if let Some(i) = (0..ECHO_ROWS)
                        .find(|&i| self.list.fresh(i).is_some_and(|r| r.row.path == p))
                    {
                        self.list.select(i);
                    }
                }
            },
            None => {
                if self.top_at.is_some() {
                    self.set_top_at(None);
                }
            }
        }
    }

    /// Note a scroll the person made: once the view is `FAR_SCROLL` rows down, the run's
    /// matches are kept (`fetch`).
    pub(crate) fn note_scroll(&mut self) {
        if self.list.shown().0 >= FAR_SCROLL {
            self.run.scrolled_far = true;
        }
    }

    /// Fetch the rows the list wants next, if any: those in view first. One fetch runs at a
    /// time; when it is in, the list asks again from where it is then, so a fast scroll skips
    /// the rows it passed. Once the run's matches are kept, the rows are taken at once.
    pub(crate) fn fetch(&mut self) -> Task<Message> {
        let quotes = self.read_quotes();
        let known = self.read_known_lines();
        Task::batch([quotes, known, self.fetch_rows()])
    }

    /// Read the lines of rows in view that an index told of.
    fn read_quotes(&mut self) -> Task<Message> {
        let Some((h, r)) = self.run.handle.clone().zip(self.list.next_quotes()) else {
            return Task::none();
        };
        let (seq, live) = (self.seq, self.live.clone());
        let stop = move || live.load(Ordering::Relaxed) != seq;
        let (offset, asked) = (r.start, r.len());
        let read = move || h.read_hit_lines(offset, asked, &stop);
        self.job(or_if_lost(read, vec![None; asked]), move |lines| {
            Message::Quotes { seq, offset, lines }
        })
    }

    fn fetch_rows(&mut self) -> Task<Message> {
        let Some(h) = self.run.handle.clone() else {
            return Task::none();
        };
        // Once the person scrolls a long way (`scrolled_far`), keep the matches in the
        // background, so that rows anywhere, as a fast scroll asks for, are there at once.
        // Not before: keeping costs as much as the window at the end of the list, which most
        // searches, and the re-runs that follow changes on disk, never need.
        let keep = if self.run.scrolled_far && self.keep_asked != Some(self.seq) {
            let seq = self.seq;
            self.keep_asked = Some(seq);
            let h = h.clone();
            blocking(move || h.keep(), move |_| Message::Kept { seq })
        } else {
            Task::none()
        };
        // With the matches kept, a fetch still out is not waited for: the rows it brings are
        // the same, and the ones in view now are taken at once.
        let at_once = h.kept_in_memory();
        if at_once {
            self.list.fetching = None;
        }
        let Some(r) = self.list.next_fetch() else {
            return keep;
        };
        let seq = self.seq;
        let words = self.list_words();
        let (offset, asked) = (r.start, r.len());
        // With the matches kept, the rows are a slice: taken here, so that a scroll shows
        // them in the frame it asked in, rather than blank rows until a fetch comes back.
        if let Some(rows) = at_once.then(|| h.rows_kept(offset, asked)).flatten() {
            let items = items_of(&h, offset, rows, &words);
            let rows = self.update(Message::Rows {
                seq,
                offset,
                items,
                asked,
                more: false,
            });
            return Task::batch([rows, keep]);
        }
        let read = move || {
            // Asked before the rows: a search inside files that was still reading may have
            // more past a short window, and one that was not has given them all.
            let more = h.content_progress().is_some_and(|p| !p.done);
            let rows = h.rows(offset, asked);
            (items_of(&h, offset, rows, &words), more)
        };
        // Rows that cannot be read end the list where they were to come: the next fetch waits
        // for this one's answer.
        let rows = self.job(
            or_if_lost(read, (Vec::new(), false)),
            move |(items, more)| Message::Rows {
                seq,
                offset,
                items,
                asked,
                more,
            },
        );
        Task::batch([rows, keep])
    }

    /// A click on the header of the similar results.
    pub(crate) fn click_header(&mut self, i: usize) -> Task<Message> {
        // The similar section's header opens or closes it, and keeps the selection.
        self.note_moved();
        self.set_top_at(None);
        self.list.select(i);
        self.toggle_section();
        self.load_preview()
    }

    /// Note a click on `on`: whether it is the second of a double click.
    pub(crate) fn clicked_again(&mut self, on: Clicked) -> bool {
        let now = Instant::now();
        let again = self
            .last_click
            .is_some_and(|(last, at)| last == on && now - at < DOUBLE_CLICK);
        self.last_click = (!again).then_some((on, now));
        if !matches!(on, Clicked::Divider(_)) {
            self.in_listing = matches!(on, Clicked::Listed(_));
        }
        again
    }

    /// A click on row `i`: it selects, and a second one opens.
    pub(crate) fn click(&mut self, i: usize) -> Task<Message> {
        self.keyed = false;
        let again = self.clicked_again(Clicked::Row(i));
        if self.pick.is_some() {
            // As in the system's picker, a tap on a file chooses it.
            let select = self.update(Message::Select(i));
            return Task::batch([select, self.update(Message::Open)]);
        }
        let on = !self.on_lead() && self.top_at.is_none() && self.list.selected == i;
        if again && on {
            return self.update(Message::Open);
        }
        if on {
            return self.tap_shows_page();
        }
        let select = self.update(Message::Select(i));
        Task::batch([select, self.tap_shows_page()])
    }

    /// A click on top hit `k`: it selects, and a second one opens.
    pub(crate) fn click_top(&mut self, k: usize) -> Task<Message> {
        self.keyed = false;
        let again = self.clicked_again(Clicked::Top(k));
        if self.pick.is_some() {
            self.note_moved();
            self.set_top_at(Some(k));
            return Task::batch([self.load_preview(), self.update(Message::Open)]);
        }
        if !self.on_lead() && self.top_at == Some(k) {
            return if again {
                self.update(Message::Open)
            } else {
                self.tap_shows_page()
            };
        }
        self.note_moved();
        self.set_top_at(Some(k));
        Task::batch([self.load_preview(), self.tap_shows_page()])
    }

    /// A right-click on top hit `k`.
    pub(crate) fn menu_for_top(&mut self, k: usize) -> Task<Message> {
        let select = if !self.on_lead() && self.top_at == Some(k) {
            Task::none()
        } else {
            self.note_moved();
            self.set_top_at(Some(k));
            self.load_preview()
        };
        Task::batch([select, self.open_context_menu()])
    }

    /// The copies of an opened row.
    pub(crate) fn copies_came(
        &mut self,
        seq: u64,
        at: usize,
        path: PathBuf,
        items: Vec<Item>,
        again: bool,
    ) -> Task<Message> {
        if seq != self.seq {
            return Task::none();
        }
        if !again {
            self.list.show_copies(at, &path, items);
            return Task::none();
        }
        self.list.refresh_copies(at, &path, items);
        self.load_preview()
    }

    /// A right-click on row `i`.
    pub(crate) fn menu_for_row(&mut self, i: usize) -> Task<Message> {
        self.keyed = false;
        let select = if !self.on_lead() && self.top_at.is_none() && self.list.selected == i {
            Task::none()
        } else {
            self.update(Message::Select(i))
        };
        Task::batch([select, self.open_context_menu()])
    }

    /// What a menu and the keys pressed in it are about: an entry of the folder previewed where
    /// the menu is of one, else the selected entry.
    pub(crate) fn subject(&self) -> Option<&Item> {
        self.listed.as_ref().or_else(|| self.selected_item())
    }

    /// Do `what` to `listed`, if it is an entry of the folder previewed, whose menu is closed by
    /// now, else to the selected entry.
    pub(crate) fn done_to(
        &mut self,
        listed: Option<Item>,
        what: impl FnOnce(&mut App) -> Task<Message>,
    ) -> Task<Message> {
        self.listed = listed;
        let done = what(self);
        // A menu that opened, to ask about it, is of it still, and lets go of it as it closes.
        if self.menu.is_none() {
            self.listed = None;
        }
        done
    }

    /// A click on an entry of the folder previewed: a second one opens it. So does a tap, as
    /// nothing marks what one is on.
    pub(crate) fn click_listed(&mut self, path: &Path, is_dir: bool) -> Task<Message> {
        self.keyed = false;
        let mut of = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(path, &mut of);
        let on = Clicked::Listed(std::hash::Hasher::finish(&of));
        if !self.clicked_again(on) && !system::touch() {
            return Task::none();
        }
        let item = Item::new(data::row_of(path, is_dir), &[]);
        self.done_to(Some(item), |app| app.update(Message::Open))
    }

    /// A right-click on one.
    pub(crate) fn menu_for_listed(&mut self, path: &Path, is_dir: bool) -> Task<Message> {
        self.keyed = false;
        // One of the first view's lines is not waited for any more.
        self.menu_waits = None;
        self.drop_menu();
        self.listed = Some(Item::new(data::row_of(path, is_dir), &[]));
        self.open_context_menu()
    }

    /// The arrows and the page keys: `d` lines on from the selection.
    pub(crate) fn move_selection(&mut self, d: i64) -> Task<Message> {
        let tops = self.top_hits().len() as i64;
        if self.list.row_count() == 0 && tops == 0 {
            return Task::none();
        }
        let on_lead = self.on_lead();
        self.note_moved();
        // The top hits come first, then the results: one line to move along.
        let at = match self.top_at {
            _ if on_lead => -1,
            Some(k) => k as i64,
            None => tops + self.list.selected as i64,
        };
        // An answer is over them all.
        let first = if self.leads() { -1 } else { 0 };
        let last = tops + self.list.row_count() as i64 - 1;
        let mut to = at.saturating_add(d).clamp(first, last);
        if to < 0 {
            self.lead_left = false;
            self.list.scroll_by(-self.list.scroll);
            self.note_scroll();
            return Task::batch([self.fetch(), self.load_preview()]);
        }
        if to >= tops && self.list.is_idle((to - tops) as usize) {
            // A row always follows it.
            to += if d < 0 && to > 0 { -1 } else { 1 };
        }
        if to < tops {
            self.set_top_at(Some(to as usize));
            self.fit_list();
            let (top, bottom) = view::top_hit_place(self, to as usize);
            // In a low window the hit itself, not all that stands over the first.
            let top = top.max(bottom - self.list.height);
            self.list.reveal_part(top.into(), bottom.into());
        } else {
            self.set_top_at(None);
            self.fit_list();
            let i = (to - tops) as usize;
            self.list.select(i);
            self.list.reveal();
            if i == 0 || i == 1 && self.list.is_idle(0) {
                // The first, with its heading, or with all that stands over it where no key goes.
                let heading = f64::from(view::heading_height());
                let top = match tops {
                    0 => 0.0,
                    _ => self.list.above() - heading,
                };
                let bottom = self.list.top(i) + f64::from(self.list.row_height(i));
                let top = top.max(bottom - f64::from(self.list.height));
                self.list.reveal_part(top, bottom);
            }
        }
        self.note_scroll();
        Task::batch([self.fetch(), self.load_preview()])
    }

    /// The rows above the results.
    pub(crate) fn top_hits_came(&mut self, seq: u64, hits: Vec<TopItem>) -> Task<Message> {
        if seq != self.seq {
            return Task::none();
        }
        let was = self.selected_top().map(|t| t.item.row.path.clone());
        // A query's first top hits take the selection, even when they come with a
        // re-run (the index was still loading for the first), unless it was moved.
        let fresh = self.top_fresh && !self.moved && !hits.is_empty();
        if fresh {
            self.top_fresh = false;
        }
        if !hits.is_empty() {
            self.top_window.get_or_insert(self.window_height);
        }
        self.top = hits;
        let at = if self.top.is_empty() {
            None
        } else if fresh {
            Some(0)
        } else {
            // A re-run keeps the selected top hit where it went, or the first.
            was.map(|p| {
                self.top
                    .iter()
                    .position(|t| t.item.row.path == p)
                    .unwrap_or(0)
            })
        };
        self.set_top_at(at);
        self.drop_echoed_top();
        self.load_preview()
    }

    /// Rows read for the list.
    pub(crate) fn rows_came(
        &mut self,
        seq: u64,
        offset: usize,
        items: Vec<Item>,
        asked: usize,
        more: bool,
    ) -> Task<Message> {
        if seq != self.seq {
            return Task::none();
        }
        self.rows_seq = seq;
        self.run.searching = None;
        if let Some(run) = self.waiting.take() {
            run.end(true);
        }
        if !items.is_empty() {
            startup::mark("first_rows");
        }
        self.list.growing = more;
        self.run.reading = self.run.handle.as_ref().and_then(|h| h.content_progress());
        self.run.error = self.run.handle.as_ref().and_then(|h| h.too_large());
        self.list.put(offset, items, asked);
        self.forget_gone();
        if offset < ECHO_ROWS {
            self.drop_echoed_top();
        }
        // Held at its guard, the search reads nothing until asked to: no fetch until
        // then, or this would ask again at once.
        if self.run.reading.is_some_and(|p| p.held) {
            self.list.fetching = None;
            return Task::none();
        }
        // The preview follows the selected entry, once it is known and when it changed.
        let preview = self.load_preview();
        let slow = self.look_slow();
        Task::batch([self.fetch(), preview, self.reread_copies(), slow])
    }

    /// The scrollbar's thumb is let go.
    pub(crate) fn bar_release(&mut self) -> Task<Message> {
        if self.drag.is_some() {
            return self.end_drag();
        }
        if self.pane_drag.take().is_some() {
            if let (Some(dir), Some(w)) = (&self.store_dir, self.pane_width) {
                let w = format!("{}", w.round());
                keep_pref(dir, store::PREF_PANE_WIDTH, &w);
            }
            return self.sharpen_preview();
        }
        if self.list.drag.is_none() {
            // The widget that started the drag and the shell's backstop both send
            // this, so the second (or one with no drag) changes nothing.
            return self.same();
        }
        self.list.bar_release();
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::PAGE;
    use crate::testing::*;

    #[test]
    fn similar_results_sit_below_the_exact_ones_behind_a_header_enter_opens() {
        let dir = testkit::TempDir::new();
        for n in ["report.txt", "rprt-notes.md"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        let _ = app.update(Message::QueryChanged("rprt".into()));
        let (seq, h) = (app.seq, app.run.handle.clone().unwrap());
        let words = app.list_words();
        let counts = h.type_counts();
        let _ = app.update(Message::Counts { seq, counts });
        let items: Vec<Item> = h
            .rows(0, list::PAGE)
            .into_iter()
            .map(|r| Item::new(r, &words))
            .collect();
        let asked = list::PAGE;
        let _ = app.update(Message::Rows {
            seq,
            offset: 0,
            items,
            asked,
            more: false,
        });
        let similar: Vec<Item> = app
            .engine
            .similar(&h, engine::SIMILAR_ROWS)
            .into_iter()
            .map(|s| Item::similar(s.row, &words))
            .collect();
        assert_eq!(similar.len(), 1);
        assert_eq!(similar[0].hits, vec![(0, 1), (2, 3), (4, 6)]);
        // A run typed past does not land.
        let _ = app.update(Message::Similar {
            seq: seq - 1,
            items: similar.clone(),
        });
        assert_eq!(app.list.row_count(), 1);
        let _ = app.update(Message::Similar {
            seq,
            items: similar,
        });
        // The exact row, then the header, closed.
        assert_eq!(app.list.row_count(), 2);
        let _ = app.update(Message::Move(1));
        assert!(app.list.is_header(app.list.selected));
        assert!(app.selected_item().is_none());
        let _ = app.update(Message::Open);
        assert_eq!(app.list.row_count(), 3, "Enter opens the section");
        let _ = app.update(Message::Move(1));
        assert_eq!(app.selected_item().unwrap().row.name, "report.txt");
        // A click on the header closes it again and takes the selection.
        let _ = app.update(Message::Click(1));
        assert_eq!(app.list.row_count(), 2);
        assert_eq!(app.list.selected, 1);
    }

    #[test]
    fn rows_of_an_old_run_are_dropped() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("a".into()));
        let old = app.seq;
        let _ = app.update(Message::QueryChanged("ab".into()));
        let _ = app.update(Message::Rows {
            seq: old,
            offset: 0,
            items: items(rows(5)),
            asked: PAGE,
            more: false,
        });
        assert!(app.list.get(0).is_none());
        // The current run's rows at any offset are taken.
        let _ = app.update(page(&app, PAGE, rows(2 * PAGE)[PAGE..].to_vec(), true));
        assert_eq!(
            app.list.get(PAGE).unwrap().row.path,
            PathBuf::from("/r/128")
        );
    }

    #[test]
    fn kept_matches_fill_the_view_in_the_frame_it_moved_to() {
        let dir = testkit::TempDir::new();
        for i in 0..900 {
            std::fs::write(dir.join(format!("f{i:03}.txt")), "x").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        let _ = app.update(Message::QueryChanged("f".into()));
        settle(&mut app);
        let seq = app.seq;
        // A short move keeps nothing.
        let _ = app.update(Message::Move(10));
        assert_eq!(app.keep_asked, None);
        // Far down: the rows there are fetched in the background, and nothing answers; the
        // matches are asked to be kept.
        let _ = app.update(Message::Move(690));
        assert_eq!(app.list.selected, 700);
        assert_eq!(app.keep_asked, Some(seq));
        assert!(app.list.get(700).is_none());
        assert!(app.list.fetching.is_some());
        // Once the matches are kept, the rows in view are there at once.
        assert!(app.run.handle.as_ref().unwrap().keep());
        let _ = app.update(Message::Kept { seq });
        // The rows the run's own windows give there, from a handle that keeps nothing.
        let h = app.engine.search("f", app.order.sort()).unwrap();
        let at = |i: usize| h.rows(i, 1).remove(0).path;
        assert_eq!(app.list.get(700).unwrap().row.path, at(700));
        let _ = app.update(Message::Move(-650));
        assert_eq!(app.list.get(50).unwrap().row.path, at(50));
        // A re-run after a change on disk keeps nothing until the person scrolls far again.
        let _ = app.rerun_quietly();
        assert!(!app.run.scrolled_far);
    }

    #[test]
    fn merged_copies_show_as_one_row_that_opens_to_list_them() {
        let dir = testkit::TempDir::new();
        for d in ["a", "b", "c"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
            std::fs::write(dir.join(d).join("same.txt"), "xy").unwrap();
            std::fs::write(dir.join(d).join(format!("only-{d}.txt")), "x").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        app.merge_copies = true;
        let _ = app.update(Message::QueryChanged("txt".into()));
        settle(&mut app);
        let seq = app.seq;
        let h = app.run.handle.clone().unwrap();
        let items = items_of(&h, 0, h.rows(0, PAGE), &[]);
        let _ = app.update(Message::Rows {
            seq,
            offset: 0,
            items,
            asked: PAGE,
            more: false,
        });
        // Three "only" files and one row for the three copies.
        assert_eq!(app.list.row_count(), 4);
        let at = (0..4)
            .find(|&i| app.list.get(i).unwrap().row.name == "same.txt")
            .unwrap();
        assert_eq!(app.list.get(at).unwrap().copies, 3);
        let names = |app: &App| -> Vec<String> {
            app.menu_entries(MenuKind::Item)
                .into_iter()
                .map(|e| e.name)
                .collect()
        };
        let _ = app.update(Message::Select(at));
        assert!(names(&app).iter().any(|n| n == "Show 3 copies"));
        // Opening reads the copies off the window's thread; their answer opens the group.
        let _ = app.update(Message::ToggleCopies(at));
        let path = app.list.get(at).unwrap().row.path.clone();
        let copies = h
            .copies(at)
            .into_iter()
            .skip(1)
            .map(|r| Item::new(r, &[]))
            .collect();
        let _ = app.update(Message::Copies {
            seq,
            at,
            path,
            items: copies,
            again: false,
        });
        assert_eq!(app.list.row_count(), 6);
        assert!(app.list.is_copy(at + 1) && app.list.is_copy(at + 2));
        let folders: std::collections::BTreeSet<PathBuf> = (at..at + 3)
            .map(|i| app.list.get(i).unwrap().row.folder.clone())
            .collect();
        assert_eq!(folders.len(), 3, "each copy where it is");
        // A copy is a row like any other; the menu hides the copies from it too.
        let _ = app.update(Message::Select(at + 2));
        assert!(names(&app).iter().any(|n| n == "Hide copies"));
        let _ = app.update(Message::ToggleCopies(at + 2));
        assert_eq!(app.list.row_count(), 4);
        assert_eq!(app.list.selected, at);
    }

    /// The run's rows, as the window's fetch gives them.
    fn rows_of_run(app: &mut App) {
        let seq = app.seq;
        let h = app.run.handle.clone().unwrap();
        let items = items_of(&h, 0, h.rows(0, PAGE), &[]);
        let _ = app.update(Message::Rows {
            seq,
            offset: 0,
            items,
            asked: PAGE,
            more: false,
        });
    }

    #[test]
    fn an_open_groups_copies_are_read_again_after_a_change() {
        let dir = testkit::TempDir::new();
        for d in ["a", "b", "c"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
            std::fs::write(dir.join(d).join("same.txt"), "xy").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine.clone());
        app.merge_copies = true;
        let _ = app.update(Message::QueryChanged("same".into()));
        settle(&mut app);
        rows_of_run(&mut app);
        assert_eq!(app.list.row_count(), 1);
        let group = app.list.get(0).unwrap().row.path.clone();
        let h = app.run.handle.clone().unwrap();
        let items = h
            .copies(0)
            .into_iter()
            .skip(1)
            .map(|r| Item::new(r, &[]))
            .collect();
        let _ = app.update(Message::Copies {
            seq: app.seq,
            at: 0,
            path: group.clone(),
            items,
            again: false,
        });
        assert_eq!(app.list.row_count(), 3);
        // The selected copy is trashed; the index sees it go.
        let _ = app.update(Message::Select(1));
        let gone = app.list.get(1).unwrap().row.path.clone();
        std::fs::remove_file(&gone).unwrap();
        engine.index_once();
        let _ = app.update(Message::EngineChanged);
        let seq = app.seq;
        assert!(
            app.run.handle.as_ref().unwrap().merges(),
            "a re-run merges too"
        );
        settle(&mut app);
        rows_of_run(&mut app);
        assert_eq!(app.list.get(0).unwrap().copies, 2);
        // The copies are asked for again, once; the last run's stay until they come.
        assert_eq!(app.list.stale_copies(), Some((0, group.clone())));
        assert_eq!(app.copies_read, Some(seq));
        assert_eq!(app.list.row_count(), 3);
        let h = app.run.handle.clone().unwrap();
        let items = h
            .copies(0)
            .into_iter()
            .skip(1)
            .map(|r| Item::new(r, &[]))
            .collect();
        let _ = app.update(Message::Copies {
            seq,
            at: 0,
            path: group,
            items,
            again: true,
        });
        assert_eq!(app.list.open_at(), Some(0));
        assert_eq!(app.list.row_count(), 2);
        assert!(app.list.is_copy(1));
        assert_ne!(app.list.get(1).unwrap().row.path, gone);
        assert_ne!(app.selected_item().unwrap().row.path, gone);
    }

    #[test]
    fn a_rerun_keeps_a_selection_far_down() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(Message::Counts {
            seq: app.seq,
            counts: TypeCounts {
                all: 100_000,
                other: 100_000,
                ..TypeCounts::default()
            },
        });
        let _ = app.update(Message::Move(50_000));
        assert_eq!(app.list.selected, 50_000);
        let _ = app.update(page(&app, 49_920, rows(50_048)[49_920..].to_vec(), true));
        assert_eq!(
            app.selected_item().unwrap().row.path,
            PathBuf::from("/r/50000")
        );

        // The index changed: one entry came in above it.
        let _ = app.rerun_quietly();
        let fetch = app
            .list
            .fetching
            .clone()
            .expect("a fetch around the selection");
        assert!(
            fetch.contains(&50_000) && fetch.len() <= 4 * PAGE,
            "{fetch:?}"
        );
        let shifted: Vec<Row> = fetch
            .clone()
            .map(|i| row(&format!("/r/{}", i.wrapping_sub(1))))
            .collect();
        let _ = app.update(page(&app, fetch.start, shifted, true));
        assert_eq!(app.list.selected, 50_001);
        assert_eq!(
            app.selected_item().unwrap().row.path,
            PathBuf::from("/r/50000")
        );
        // A new query starts over at the top.
        let _ = app.update(Message::QueryChanged("x".into()));
        assert_eq!(app.list.selected, 0);
        assert_eq!(app.list.scroll, 0.0);
    }

    fn selected_path(app: &App) -> Option<PathBuf> {
        app.selected_item().map(|i| i.row.path.clone())
    }

    /// A top hit that is also one of the first results is left out of the top hits, in
    /// either order of arrival, and the selection stays on the same file.
    #[test]
    fn a_top_hit_already_among_the_first_results_is_left_out() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(top_hits(&app, &["/r/0", "/t/b"]));
        assert_eq!(
            app.top
                .iter()
                .map(|t| t.item.row.path.clone())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("/t/b")]
        );
        assert_eq!(app.top_at, None);
        assert_eq!(selected_path(&app), Some("/r/0".into()));
        // The top hits first, then the rows.
        let _ = app.update(Message::QueryChanged("re".into()));
        let _ = app.update(top_hits(&app, &["/r/1"]));
        assert_eq!(app.top_at, Some(0));
        let _ = app.update(page(&app, 0, rows(3), false));
        assert!(app.top.is_empty());
        assert_eq!(selected_path(&app), Some("/r/1".into()));
    }

    #[test]
    fn top_hits_come_first_and_the_arrows_go_through_them_into_the_results() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(3), false));
        assert_eq!(selected_path(&app), Some("/r/0".into()));
        let _ = app.update(top_hits(&app, &["/t/a", "/t/b"]));
        // A new query's first top hit is what Enter opens.
        assert_eq!(app.top_at, Some(0));
        assert_eq!(selected_path(&app), Some("/t/a".into()));
        let _ = app.update(Message::Key(Press::Down));
        assert_eq!(selected_path(&app), Some("/t/b".into()));
        let _ = app.update(Message::Key(Press::Down));
        assert_eq!(app.top_at, None);
        assert_eq!(selected_path(&app), Some("/r/0".into()));
        let _ = app.update(Message::Key(Press::Up));
        assert_eq!(selected_path(&app), Some("/t/b".into()));
        let _ = app.update(Message::Key(Press::CtrlEnd));
        assert_eq!(selected_path(&app), Some("/r/2".into()));
        let _ = app.update(Message::Key(Press::CtrlHome));
        assert_eq!(selected_path(&app), Some("/t/a".into()));
        // A click on a result takes the selection out of the top hits, and back.
        let _ = app.update(Message::Click(1));
        assert_eq!(selected_path(&app), Some("/r/1".into()));
        let _ = app.update(Message::TopClick(1));
        assert_eq!(selected_path(&app), Some("/t/b".into()));
        // Its menu offers to pin it for the words typed.
        let names: Vec<String> = app
            .menu_entries(MenuKind::Item)
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(
            names
                .iter()
                .any(|n| n == "Always first for \u{201c}r\u{201d}"),
            "{names:?}"
        );
        // Words gone: no top hits.
        let _ = app.update(Message::QueryChanged(String::new()));
        assert!(app.top.is_empty() && app.top_at.is_none());
    }

    #[test]
    fn top_hits_that_come_late_leave_a_moved_selection_where_it_is() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::Key(Press::Down));
        let _ = app.update(top_hits(&app, &["/t/a"]));
        assert_eq!(app.top_at, None);
        assert_eq!(selected_path(&app), Some("/r/1".into()));
        // Up from the first result reaches them.
        let _ = app.update(Message::Key(Press::Up));
        let _ = app.update(Message::Key(Press::Up));
        assert_eq!(selected_path(&app), Some("/t/a".into()));
    }

    #[test]
    fn top_hits_that_come_only_once_the_index_is_in_still_take_the_selection() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(top_hits(&app, &[]));
        let _ = app.rerun_quietly();
        let _ = app.update(top_hits(&app, &["/t/a"]));
        assert_eq!(app.top_at, Some(0));
        // Later re-runs leave the selection to the person.
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::Key(Press::Down));
        let _ = app.rerun_quietly();
        let _ = app.update(top_hits(&app, &["/t/a"]));
        assert_eq!(app.top_at, None);
    }

    #[test]
    fn a_rerun_keeps_the_selected_top_hit_and_old_runs_are_dropped() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("r".into()));
        let old = top_hits(&app, &["/t/x"]);
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(top_hits(&app, &["/t/a", "/t/b"]));
        let _ = app.update(Message::Key(Press::Down));
        let _ = app.rerun_quietly();
        let _ = app.update(old);
        assert_eq!(
            selected_path(&app),
            Some("/t/b".into()),
            "an old run's hits"
        );
        let _ = app.update(top_hits(&app, &["/t/b", "/t/a"]));
        assert_eq!(app.top_at, Some(0));
        assert_eq!(selected_path(&app), Some("/t/b".into()));
    }

    /// Sixty results in a window that shows seventeen, with `hits` over them.
    fn under(hits: &[&str]) -> App {
        let mut app = app();
        (app.width, app.height, app.window_height) = (1100.0, 700.0, 700.0);
        app.preview = Some(false);
        app.list.height = 500.0;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(60), false));
        let _ = app.update(top_hits(&app, hits));
        app
    }

    /// A re-run that finds `found` and the top hits `hits`.
    fn rerun(app: &mut App, found: Vec<Row>, hits: &[&str]) {
        let _ = app.rerun_quietly();
        let both = vec![page(app, 0, found, false), top_hits(app, hits)];
        let _ = app.update(Message::Together(both));
    }

    /// Files saved one after another come in as the first rows. What stands over them stays where
    /// it is while nobody scrolls, and rows scrolled to stay under the eye.
    #[test]
    fn files_that_come_in_first_leave_the_top_hits_where_they_are() {
        let hits = ["/t/a", "/t/b"];
        let mut app = under(&hits);
        assert!(app.list.above() > 0.0);
        for k in 1..4 {
            let new = (0..k).rev().map(|j| row(&format!("/new/{j}")));
            rerun(&mut app, new.chain(rows(60)).collect(), &hits);
            assert_eq!((app.list.scroll, app.top_at), (0.0, Some(0)), "{k}");
        }
        // The other layout's rows alone, which leave the selection to the list.
        let mut app = under(&[]);
        let other = vec![Item::new(row("/o/1"), &[])];
        app.readings.other = Some(crate::view::testing::other_reading(other));
        let _ = app.update(Message::Noop);
        assert!(app.list.above() > 0.0);
        let _ = app.rerun_quietly();
        let other = vec![Item::new(row("/o/1"), &[])];
        app.readings.other = Some(crate::view::testing::other_reading(other));
        let more = [row("/new")].into_iter().chain(rows(60)).collect();
        let _ = app.update(page(&app, 0, more, false));
        assert_eq!(app.list.scroll, 0.0);
        // A row the person chose keeps its place on screen, whether they scrolled to it or not.
        for lines in [30, 8] {
            let mut app = under(&hits);
            let _ = app.update(Message::Move(lines));
            assert_eq!(app.list.scroll > 0.0, lines == 30);
            let at = |app: &App| app.list.top(app.list.selected) - app.list.scroll;
            let (was, path) = (at(&app), selected_path(&app));
            for k in 1..4 {
                let new = (0..k).rev().map(|j| row(&format!("/new/{j}")));
                rerun(&mut app, new.chain(rows(60)).collect(), &hits);
                assert_eq!((at(&app), selected_path(&app)), (was, path.clone()));
            }
        }
    }

    /// No key goes to the other layout's rows, so the first result brings them into view.
    #[test]
    fn the_keys_bring_back_what_stands_over_the_first_result() {
        let mut app = under(&[]);
        let other = vec![Item::new(row("/o/1"), &[])];
        app.readings.other = Some(crate::view::testing::other_reading(other));
        let _ = app.update(Message::Noop);
        let _ = app.update(Message::Key(Press::CtrlEnd));
        assert!(!app.list.above_shows());
        let _ = app.update(Message::Key(Press::CtrlHome));
        assert_eq!((app.list.selected, app.list.scroll), (0, 0.0));
        // The heading over the results, where the keys go on to the top hits.
        let mut app = under(&["/t/a", "/t/b"]);
        let _ = app.update(Message::Key(Press::CtrlEnd));
        let _ = app.update(Message::Move(-59));
        assert_eq!((app.top_at, app.list.selected), (None, 0));
        let heading = f64::from(view::heading_height());
        assert_eq!(app.list.scroll, app.list.above() - heading);
    }

    /// A re-run changes the top hits during a drag: the rows stay under the pointer, or the drag
    /// of one ends, as it does where the list moves otherwise.
    #[test]
    fn top_hits_that_go_during_a_drag_move_no_row_under_it() {
        let at = |app: &App| app.list.top(20) - app.list.scroll;
        for grip in [Grip::Divider(0), Grip::Row(RowAt::List(20), 28.0)] {
            let mut app = under(&["/t/a", "/t/b"]);
            app.list.scroll_by(400.0);
            let _ = app.update(Message::TableGrab(grip, iced::Point::ORIGIN));
            assert!(app.drag.is_some());
            let was = at(&app);
            rerun(&mut app, rows(60), &["/t/a"]);
            assert_eq!(at(&app), was);
            assert_eq!(app.drag.is_some(), matches!(grip, Grip::Divider(_)));
        }
        // Where they are the same but for one the results show too, which each run finds again,
        // nothing changed.
        let hits = ["/t/a", "/r/1"];
        let mut app = under(&hits);
        assert_eq!(app.top.len(), 1);
        let grip = Grip::Row(RowAt::List(5), 28.0);
        let _ = app.update(Message::TableGrab(grip, iced::Point::ORIGIN));
        rerun(&mut app, rows(60), &hits);
        assert!(app.drag.is_some() && app.list.dragged().is_some());
    }

    /// The results are one folder of the disk, whose preview shows; with what it holds.
    fn folder_previewed() -> (testkit::TempDir, App) {
        let dir = testkit::TempDir::new();
        std::fs::create_dir(dir.join("sub")).unwrap();
        for f in ["a.txt", "b.txt"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let mut app = app();
        (app.width, app.preview) = (1200.0, Some(true));
        let _ = app.update(Message::QueryChanged("f".into()));
        let mut folder = row(&dir.path().display().to_string());
        folder.is_dir = true;
        let _ = app.update(page(&app, 0, vec![folder], false));
        let ask = app.asking.clone().expect("its preview is read");
        app.shown = Some(app.previews.show(ask));
        app.asking = None;
        (dir, app)
    }

    fn listing(app: &App) -> Vec<&str> {
        match app.shown.as_deref().map(|p| &p.body) {
            Some(preview::Body::Listing { entries, .. }) => {
                entries.iter().map(|e| e.path.as_str()).collect()
            }
            other => panic!("no listing: {other:?}"),
        }
    }

    fn choose(app: &mut App, name: &str) -> Task<Message> {
        let entries = app.shown_entries();
        let at = entries.iter().position(|e| e.name == name).expect(name);
        app.update(Message::MenuRun(at))
    }

    /// What the actions `task` does copy.
    fn copied(task: Task<Message>) -> Vec<String> {
        let all = messages(task).into_iter();
        all.filter_map(|m| match m {
            Message::Acted(Acted::Copy(_, text)) => Some(text),
            _ => None,
        })
        .collect()
    }

    #[test]
    fn a_second_click_on_an_entry_of_a_previewed_folder_opens_it() {
        let (dir, mut app) = folder_previewed();
        let click = |f: &str| Message::ListedClick(dir.join(f), false);
        let _ = app.update(click("a.txt"));
        let _ = app.update(click("b.txt"));
        assert!(!app.opening, "two clicks on two files");
        // (Not run: it would open on the screen of whoever runs this.)
        let _ = app.update(click("b.txt"));
        assert!(app.opening && app.listed.is_none());
        // One that went since says so, by its own name.
        let _ = app.update(click("gone.txt"));
        let open = app.update(click("gone.txt"));
        run(&mut app, open);
        let said = app.notice.clone().unwrap();
        assert!(said.contains("gone.txt"), "{said}");
        // A tap is enough.
        system::set_touch_for_test(true);
        let _ = app.update(click("a.txt"));
        assert!(app.opening);
    }

    /// Its menu is a result's, and what is chosen in it or pressed over it is done to the entry,
    /// not to the folder, which stays selected.
    #[test]
    fn the_menu_of_an_entry_of_a_previewed_folder_is_about_that_entry() {
        let (dir, mut app) = folder_previewed();
        let folder = app.selected_item().unwrap().clone();
        let names = |app: &App| -> Vec<String> {
            let all = app.shown_entries().into_iter();
            all.map(|e| e.name)
                .filter(|n| !n.starts_with("Always first"))
                .collect()
        };
        let file = dir.join("a.txt");
        let menu = Message::ListedMenu(file.clone(), false);
        let _ = app.update(Message::RightPress(iced::Point::new(900.0, 300.0)));
        let _ = app.update(menu.clone());
        assert_eq!(app.menu.as_ref().unwrap().anchor.unwrap().x, 900.0);
        assert_eq!(app.menu_is_of().as_deref(), Some("a.txt"));
        assert_eq!(app.usage_target(), Some(file.clone()));
        let of_entry = names(&app);
        let _ = app.update(Message::CloseMenu);
        assert!(app.listed.is_none());

        // The same lines as for the file as a result.
        let mut other = self::app();
        let _ = other.update(Message::QueryChanged("f".into()));
        let _ = other.update(page(
            &other,
            0,
            vec![row(&file.display().to_string())],
            false,
        ));
        let _ = other.update(Message::RowMenu(0));
        assert_eq!(of_entry, names(&other));

        let _ = app.update(menu.clone());
        let copy = choose(&mut app, "Copy name");
        assert!(app.menu.is_none() && app.listed.is_none());
        assert_eq!(copied(copy), ["a.txt"]);
        let _ = app.update(menu.clone());
        let copy = app.update(Message::Key(Press::CtrlShiftC));
        assert_eq!(copied(copy), ["a.txt"]);

        // Deleting, by the menu and by its keys, asks about the file.
        for ask in [Message::AskDelete, Message::Key(Press::ShiftDelete)] {
            let _ = app.update(menu.clone());
            let _ = app.update(ask);
            assert_eq!(app.deleting.as_ref().unwrap().row.path, file);
            let _ = app.update(Message::Key(Press::Esc));
            assert!(app.menu.is_none() && app.deleting.is_none());
        }
        let _ = app.update(menu);
        drop(app.update(Message::Key(Press::Delete)));
        assert!(!app.is_going(&folder.row.path));
        assert_eq!(app.is_going(&file), system::deeds().trash);

        // Without a menu the keys are of the selected folder again, but for those that delete:
        // they wait until a result is chosen.
        assert_eq!(app.subject(), Some(&folder));
        let _ = app.update(Message::Select(0));
        let _ = app.update(Message::ListedClick(dir.join("b.txt"), false));
        let _ = app.update(Message::Key(Press::ShiftDelete));
        assert!(app.menu.is_none());
        let _ = app.update(Message::Click(0));
        let _ = app.update(Message::Key(Press::ShiftDelete));
        assert_eq!(app.deleting.as_ref().unwrap().row.path, folder.row.path);
    }

    /// Also where the question comes by a key or later, as no bin takes the entry.
    #[test]
    fn the_question_about_a_listed_entry_keeps_to_it() {
        let (dir, mut app) = folder_previewed();
        let _ = app.update(Message::Select(0));
        let file = dir.join("a.txt");
        for late in [false, true] {
            let _ = app.update(Message::ListedMenu(file.clone(), false));
            if late {
                drop(choose(&mut app, &format!("Move to the {}", system::TRASH)));
                let no = appcore::actions::Stays::NoBin("no bin".into());
                let row = Box::new(row(&file.display().to_string()));
                let _ = app.update(Message::TakenAway(row, app::removal::Taken::Not(no)));
            } else {
                let _ = app.update(Message::Key(Press::ShiftDelete));
            }
            assert_eq!(app.deleting.as_ref().unwrap().row.path, file);
            assert_eq!(app.subject().unwrap().row.path, file);
            let _ = app.update(Message::Key(Press::Esc));
            assert!(app.menu.is_none() && app.listed.is_none());
            // Nor does the key take the folder then.
            let _ = app.update(Message::Key(Press::Delete));
            assert!(app.going.is_empty() && app.deleting.is_none());
        }
    }

    #[test]
    fn a_previewed_folder_lists_no_more_what_was_deleted_from_it() {
        let (dir, mut app) = folder_previewed();
        assert_eq!(listing(&app), ["sub", "a.txt", "b.txt"]);
        let _ = app.update(Message::ListedMenu(dir.join("a.txt"), false));
        let _ = app.update(Message::AskDelete);
        let going = choose(&mut app, "Delete for good");
        run(&mut app, going);
        assert!(!dir.join("a.txt").exists() && dir.join("b.txt").exists());
        assert_eq!(listing(&app), ["sub", "b.txt"]);
    }
}
