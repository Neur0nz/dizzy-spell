//! The query line: typing, Tab and its suggestions, and the window's keys.

use crate::*;

impl App {
    /// Set the query text as typed (or written in by a suggestion) and search it.
    pub(crate) fn set_text(&mut self, q: String) -> Task<Message> {
        // Pasted direction marks would keep a word from matching (see the function).
        self.line.text = data::without_direction_controls(&q).into_owned();
        self.read_list_name();
        self.absorb_filters();
        if let Some(w) = &mut self.space {
            w.typing = true;
        }
        self.first.at = 0;
        // Each new query chooses its reading by what it finds. The reading in the list stays
        // meanwhile, so typing on in the wrong layout does not flash an empty list.
        self.readings.chosen = false;
        self.search()
    }

    /// Put `query`, a whole one, in the line in place of what it holds, its filters as tokens.
    pub(crate) fn write_line(&mut self, query: &str) {
        let query = query.trim();
        self.line.text = match query {
            "" => String::new(),
            _ => format!("{query} "),
        };
        self.line.filters.clear();
        self.read_list_name();
        self.absorb_filters();
    }

    /// Give the query field the focus, after something that took it or never had it. Not in the
    /// disk space window, whose list has keys of its own that a field with the focus takes (Left,
    /// Right, Backspace); what is typed goes to the field all the same (`App::type_ahead`).
    pub(crate) fn to_query(&self) -> Task<Message> {
        match self.space {
            Some(_) => Task::none(),
            None => operation::focus(self.query_id()),
        }
    }

    /// Search a query line changed otherwise than by typing: what Tab offered and the reading
    /// chosen were for the line before.
    pub(crate) fn search_line(&mut self) -> Task<Message> {
        self.line.cycle = None;
        self.readings.chosen = false;
        self.first.at = 0;
        self.search()
    }

    /// The grey text after the caret: what taking the first suggestion adds.
    pub fn ghost(&self) -> Option<String> {
        self.line.ghost()
    }

    /// The suggestions the line above the query lists, and which one is written in (while
    /// Tab steps through them) or would be. In the disk space window only while typing: from
    /// its list, Tab goes to the next one.
    pub fn suggestions(&self) -> Option<(suggest::Offer, usize, bool)> {
        if self.space.as_ref().is_some_and(|w| !w.typing) {
            return None;
        }
        if self.no_search() || self.rolls() {
            return None;
        }
        self.line.suggestions()
    }

    /// Write `text` in as the query, done with suggesting, the caret at its end.
    pub(crate) fn take(&mut self, text: String) -> Task<Message> {
        self.line.cycle = None;
        let search = self.set_text(text);
        Task::batch([search, operation::move_cursor_to_end(self.query_id())])
    }

    /// Tab (or Shift+Tab, `forward` false): write in the first suggestion, then step through
    /// the others in place (`QueryLine::tab`). With nothing to suggest, Tab swaps the readings.
    fn tab(&mut self, forward: bool) -> Task<Message> {
        if self.rolls() {
            return self.roll_again();
        }
        if self.no_search() {
            return Task::none();
        }
        match self.line.tab(forward) {
            Tab::Write(text) => {
                let search = self.set_text(text);
                Task::batch([search, operation::move_cursor_to_end(self.query_id())])
            }
            Tab::Swap => self.update(Message::SwapReading),
            Tab::Nothing => Task::none(),
        }
    }

    /// Type-to-search: keys typed while no field has focus go on the end of the open field,
    /// the menu's search when a menu with one is open, else the query, and it takes focus
    /// with the caret at the end, so the next keys go straight in. Settings has several
    /// fields and none is the obvious one, so there Tab or a click picks the field.
    pub(crate) fn type_ahead(&mut self, typed: &str) -> Task<Message> {
        if self.recording.is_some() || (self.settings_open && self.menu.is_none()) {
            return Task::none();
        }
        if let Some(m) = &self.menu {
            // Space ticks a line, as in any list of boxes.
            let boxes = matches!(
                m.kind,
                MenuKind::Columns | MenuKind::Title(_) | MenuKind::Order
            );
            if boxes && typed == " " {
                return self.press(Press::Enter);
            }
            let field = m.anchor.is_none() && !boxes && m.kind != MenuKind::Status;
            if !field || (m.query.is_empty() && typed.trim().is_empty()) {
                return Task::none();
            }
            let q = format!("{}{typed}", m.query);
            // Typed on a keyboard: Enter runs the first entry, so it is marked.
            self.keyed = true;
            let run = self.update(Message::MenuQuery(q));
            return Task::batch([run, operation::focus(self.menu_query_id())]);
        }
        // A space starts nothing: it would only be a blank query.
        if self.line.text.is_empty() && typed.trim().is_empty() {
            return Task::none();
        }
        let q = format!("{}{typed}", self.line.text);
        let run = self.update(Message::QueryChanged(q));
        // `focus` puts the caret at the end, after what was just typed.
        Task::batch([run, operation::focus(self.query_id())])
    }

    /// Esc after Tab: the query line as it was before the first Tab.
    fn undo_cycle(&mut self) -> Task<Message> {
        let Some(text) = self.line.undo_cycle() else {
            return Task::none();
        };
        let search = self.set_text(text);
        // Esc also took focus from the field: give it back.
        Task::batch([
            search,
            operation::focus(self.query_id()),
            operation::move_cursor_to_end(self.query_id()),
        ])
    }

    /// The status panel scrolled by `key`, if it does that.
    fn scroll_status(&self, key: Press) -> Option<Task<Message>> {
        use iced::widget::scrollable::{AbsoluteOffset, RelativeOffset};
        const LINE: f32 = 48.0;
        const PAGE: f32 = 320.0;
        let id = self.status_scroll_id();
        let by = |y| operation::scroll_by(self.status_scroll_id(), AbsoluteOffset { x: 0.0, y });
        Some(match key {
            Press::Up => by(-LINE),
            Press::Down => by(LINE),
            Press::PageUp => by(-PAGE),
            Press::PageDown => by(PAGE),
            Press::CtrlHome => operation::snap_to(id, RelativeOffset::START),
            Press::CtrlEnd => operation::snap_to(id, RelativeOffset::END),
            _ => return None,
        })
    }

    /// Close the menu, and do what `key` does to what the menu was about.
    fn press_for_menu(&mut self, key: Press) -> Task<Message> {
        let listed = self.listed.clone();
        let close = self.close_menu();
        let done = self.done_to(listed, |app| app.press(key));
        Task::batch([close, done])
    }

    pub(crate) fn press(&mut self, key: Press) -> Task<Message> {
        let finding = self.menu.is_none() && self.finding.as_ref().is_some_and(|f| f.focused);
        let key = match key {
            Press::ShiftEnter if !finding => Press::Enter,
            key => key,
        };
        if key.moves(0, 1).is_some() || matches!(key, Press::Tab | Press::ShiftTab) {
            self.keyed = true;
        }
        // The settings screen takes only its own keys; the list under it stays put.
        if self.settings_open && self.menu.is_none() {
            return match key {
                Press::Esc | Press::CtrlComma => self.update(Message::CloseSettings),
                Press::CtrlK => self.open_menu(MenuKind::Actions),
                Press::F12 => self.update(Message::Shell(ForShell::ToggleTheme)),
                Press::CtrlShiftP => self.update(Message::Procs(procs::open())),
                // (While a shortcut is recorded, `update` keeps every key from here.)
                Press::Tab => settings::step(true),
                Press::ShiftTab => settings::step(false),
                _ => Task::none(),
            };
        }
        if self.space.is_some() && self.menu.is_none() {
            if let Some(task) = space::key(self, key) {
                return task;
            }
        }
        if self.menu.is_some() {
            let entries = self.shown_entries();
            let n = entries.len();
            let Some(m) = self.menu.as_mut() else {
                return Task::none();
            };
            // The entries can shrink under the highlight (the results empty while the
            // actions menu is open); keep it on an entry.
            m.at = m.at.min(n.saturating_sub(1));
            if m.kind == MenuKind::Status {
                // The arrows choose a speed while there are any.
                let arrow = matches!(key, Press::Up | Press::Down);
                if let Some(task) = self.scroll_status(key).filter(|_| !arrow || n == 0) {
                    return task;
                }
            }
            let Some(m) = self.menu.as_mut() else {
                return Task::none();
            };
            if let Some(at) = key.moves(m.at, n) {
                m.at = at;
                return self.menu_into_view();
            }
            match key {
                Press::Enter => {
                    let at = m.at;
                    return self.update(Message::MenuRun(at));
                }
                // From a page back to the menu's first entries. (Left and Backspace come here
                // only while no field has the focus.)
                Press::Esc | Press::Left | Press::Backspace if m.page.is_some() => {
                    return self.update(Message::MenuBack)
                }
                Press::Right => {
                    let page = entries.get(m.at).and_then(super::menus::page_of);
                    return page.map_or_else(Task::none, |p| self.update(Message::MenuPage(p)));
                }
                Press::Esc => return self.close_menu(),
                Press::CtrlK if m.kind == MenuKind::Actions => return self.close_menu(),
                Press::Menu if m.kind == MenuKind::Item => return self.close_menu(),
                Press::Menu => return self.open_item_menu(),
                Press::CtrlK => {
                    self.drop_menu();
                    return self.open_menu(MenuKind::Actions);
                }
                Press::F12 => return self.update(Message::Shell(ForShell::ToggleTheme)),
                Press::Up
                | Press::Down
                | Press::PageUp
                | Press::PageDown
                | Press::CtrlHome
                | Press::CtrlEnd
                | Press::Tab
                | Press::ShiftTab
                | Press::Left
                | Press::ShiftEnter
                | Press::Backspace => {}
                // The menu is of what these take away.
                Press::Delete | Press::ShiftDelete => {
                    if m.kind == MenuKind::Item && self.deleting.is_none() {
                        return self.press_for_menu(key);
                    }
                }
                Press::CtrlF if m.kind == MenuKind::Filter => return self.close_menu(),
                // Filters are of files.
                Press::CtrlF | Press::CtrlS if !self.lists_files() => {}
                Press::CtrlF => {
                    self.drop_menu();
                    return self.open_menu(MenuKind::Filter);
                }
                Press::CtrlS => {
                    self.drop_menu();
                    return self.open_menu(MenuKind::Save);
                }
                // The menus list these keys as working from anywhere: close the
                // menu, then act.
                Press::CtrlEnter
                | Press::CtrlShiftEnter
                | Press::CtrlI
                | Press::F3
                | Press::ShiftF3
                | Press::CtrlC
                | Press::CtrlShiftC
                | Press::CtrlComma
                | Press::CtrlShiftD
                | Press::CtrlShiftP
                | Press::CtrlO => {
                    return self.press_for_menu(key);
                }
            }
            return Task::none();
        }
        if let Some(task) = self.programs_key(key) {
            return task;
        }
        if let Some(task) = self.find_key(key) {
            return task;
        }
        if self.home() {
            let n = self.home_entries().len();
            let at = self.first.at.min(n.saturating_sub(1));
            if let Some(at) = key.moves(at, n) {
                self.first.at = at;
                return self.load_home_item();
            }
            match key {
                // Tab completes a name picked with `@`; on an empty query it does nothing.
                Press::Enter => {
                    self.first.at = at;
                    return self.activate_home();
                }
                Press::Tab if self.line.text.starts_with('@') => {
                    self.first.at = at;
                    return self.activate_home();
                }
                _ => {}
            }
        }
        match key {
            Press::Up => self.update(Message::Move(-1)),
            Press::Down => self.update(Message::Move(1)),
            Press::PageUp => self.update(Message::Move(-(self.list.page_rows() as i64))),
            Press::PageDown => self.update(Message::Move(self.list.page_rows() as i64)),
            Press::CtrlHome => self.update(Message::Move(i64::MIN / 2)),
            Press::CtrlEnd => self.update(Message::Move(i64::MAX / 2)),
            Press::Enter | Press::ShiftEnter => self.update(Message::Open),
            // Tab writes in a suggestion and steps through the others, or swaps the readings.
            Press::Tab => self.tab(true),
            Press::ShiftTab => self.tab(false),
            // A preview shown as a page goes back to the list first, which keeps the query, the
            // selection and where it was scrolled to.
            Press::Esc if self.page_shown() => {
                self.page = false;
                self.back = None;
                Task::none()
            }
            Press::Esc if self.line.cycle.is_some() => self.undo_cycle(),
            // Filters are of files.
            Press::CtrlS | Press::CtrlF if !self.lists_files() => Task::none(),
            Press::CtrlS => self.open_menu(MenuKind::Save),
            Press::CtrlF => self.open_menu(MenuKind::Filter),
            Press::CtrlShiftEnter if system::deeds().run_as_admin => {
                self.update(Message::Act(Action::RunAsAdmin))
            }
            Press::CtrlEnter | Press::CtrlShiftEnter => self.update(Message::Reveal),
            Press::Esc => self.update(Message::ClearQuery),
            Press::CtrlK => self.open_menu(MenuKind::Actions),
            Press::Menu => self.open_item_menu(),
            Press::CtrlI => self.update(Message::TogglePreview),
            Press::CtrlC => self.update(Message::CopyPath),
            Press::CtrlShiftC => self.update(Message::CopyName),
            Press::F12 => self.update(Message::Shell(ForShell::ToggleTheme)),
            Press::CtrlComma => self.update(Message::OpenSettings),
            Press::CtrlO if self.summon => Task::done(Message::Shell(ForShell::OpenFull)),
            Press::F3 | Press::ShiftF3 => Task::none(),
            Press::CtrlO | Press::Left | Press::Right | Press::Backspace => Task::none(),
            Press::Delete => self.delete_key(false),
            Press::ShiftDelete => self.delete_key(true),
            Press::CtrlShiftD if space::offered() => {
                Task::done(Message::Shell(ForShell::OpenSpace(None, String::new())))
            }
            Press::CtrlShiftD => Task::none(),
            Press::CtrlShiftP => self.update(Message::Procs(procs::open())),
        }
    }

    /// Esc or Back: one step out of what is typed and chosen.
    pub(crate) fn clear_query(&mut self) -> Task<Message> {
        if let Some(task) = self.leave_programs() {
            return task;
        }
        let cleared =
            self.line.text.is_empty() && self.line.filters.is_empty() && self.line.scope.is_none();
        // Back goes to the app that waits for a file, before it takes off the filters
        // that app asked for.
        if let Some(p) = &self.pick {
            if self.line.text.trim().is_empty() && self.line.scope.is_none() {
                return self.update(Message::GiveUpPick(p.id));
            }
        }
        // In the summon window, Esc with nothing left to clear puts it away.
        if self.summon && cleared {
            self.dismiss = true;
            return Task::none();
        }
        // On a phone, Back with nothing left to clear goes to the home screen.
        if cleared && system::leave() {
            return Task::none();
        }
        // On a computer Esc still takes the focus from the field, and nothing changes.
        if cleared && self.first.at == 0 {
            return operation::focus(self.query_id());
        }
        // Esc clears the words first, then the filters.
        if self.line.text.is_empty() {
            self.line.filters.clear();
            self.line.scope = None;
        }
        self.line.text.clear();
        system::empty_keyboard();
        // Esc also takes focus from the field; typing goes to the query again.
        Task::batch([self.search_line(), self.to_query()])
    }

    /// The cross in the query line.
    pub(crate) fn clear_words(&mut self) -> Task<Message> {
        self.line.text.clear();
        system::empty_keyboard();
        // The finger's press on the button took focus from the field, which put the
        // keyboard away (the window asks for it only on a tap on a field).
        system::show_keyboard();
        Task::batch([self.search_line(), operation::focus(self.query_id())])
    }

    /// A filter from the menu, in the place of one of its kind.
    pub(crate) fn add_filter(&mut self, f: Filter) -> Task<Message> {
        if self.line.filters.contains(&f) {
            return Task::none();
        }
        let before: Vec<Kind> = self.line.filters.iter().map(|f| f.kind).collect();
        filters::set(&mut self.line.filters, f);
        self.settle_new_token(&before);
        self.search_line()
    }

    /// Backspace before the words.
    pub(crate) fn take_back(&mut self) -> Task<Message> {
        // The folder is the last token of the line.
        if self.line.scope.is_some() {
            return self.update(Message::ClearScope);
        }
        let Some(last) = self.line.filters.pop() else {
            return Task::none();
        };
        // On an empty line it is text again, to change; before other words it would
        // become a token again with the next key.
        let alone = self.line.text.trim().is_empty();
        if alone {
            self.line.text = last.word;
        }
        let end = operation::move_cursor_to_end(self.query_id());
        let to_end = if alone { end } else { Task::none() };
        Task::batch([self.search_line(), to_end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    #[test]
    fn a_change_to_the_query_line_forgets_what_tab_offered() {
        let by_type = Filter::parse("type:doc").unwrap();
        for m in [
            Message::ClearQuery,
            Message::ClearWords,
            Message::AddFilter(by_type.clone()),
            Message::RemoveFilter(Kind::Size),
            Message::ApplySaved(0),
            Message::SearchIn("/r".into()),
            Message::SearchFilesIn("/r".into()),
            Message::ClearScope,
        ] {
            let mut app = app();
            app.first.saved = vec![saved("Big", "size:>1gb", None)];
            app.line.past = vec!["report 2026".into()];
            let _ = app.update(Message::AddFilter(Filter::parse("size:>1mb").unwrap()));
            let _ = app.update(Message::QueryChanged("rep".into()));
            let _ = app.update(Message::Key(Press::Tab));
            assert!(app.line.cycle.is_some());
            app.readings.chosen = true;
            let said = format!("{m:?}");
            let _ = app.update(m);
            assert!(app.line.cycle.is_none() && !app.readings.chosen, "{said}");
        }
    }

    /// The words of the search before go, its other filters stay.
    #[test]
    fn a_folder_s_files_are_searched_for_the_words_typed_next() {
        let mut app = app();
        let _ = app.update(Message::AddFilter(Filter::parse("type:doc").unwrap()));
        let _ = app.update(Message::QueryChanged("rep".into()));
        for folder in ["/r", "/s"] {
            let _ = app.update(Message::SearchFilesIn(folder.into()));
            let kinds: Vec<Kind> = app.line.filters.iter().map(|f| f.kind).collect();
            assert_eq!(kinds, [Kind::Type, Kind::Inside]);
            assert_eq!(app.line.scope.as_deref(), Some(Path::new(folder)));
            assert_eq!(app.line.text, "");
        }
    }

    #[test]
    fn tab_completes_a_filter_written_with_a_leading_colon() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("report :e".into()));
        assert_eq!(app.line.full().trim(), "report");
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.line.text, "report ext:");
        let _ = app.update(Message::QueryChanged("report :dm:7d ".into()));
        assert_eq!(words(&app), ["dm:7d"]);
    }

    #[test]
    fn tab_writes_in_a_past_search_steps_through_the_others_and_esc_undoes_it() {
        let mut app = app();
        let _ = app.update(Message::Past(vec![
            "invoice 2025 ext:pdf".into(),
            "invoices scan".into(),
            "report".into(),
        ]));
        let _ = app.update(Message::QueryChanged("inv".into()));
        assert_eq!(app.ghost().as_deref(), Some("oice 2025 ext:pdf"));
        let _ = app.update(Message::Key(Press::Tab));
        // The past search's filter is a token at once, and no grey text shows while stepping.
        assert_eq!(app.line.text, "invoice 2025 ");
        assert_eq!(words(&app), ["ext:pdf"]);
        assert_eq!(app.ghost(), None);
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.line.text, "invoices scan");
        assert!(
            words(&app).is_empty(),
            "the next one replaces the token too"
        );
        let _ = app.update(Message::Key(Press::ShiftTab));
        assert_eq!(app.line.text, "invoice 2025 ");
        let _ = app.update(Message::Key(Press::Esc));
        assert_eq!(app.line.text, "inv");
        assert!(words(&app).is_empty());
        assert!(app.line.cycle.is_none());
        // A second Esc clears, as before.
        let _ = app.update(Message::Key(Press::Esc));
        assert_eq!(app.line.text, "");
    }

    #[test]
    fn typing_keeps_what_tab_wrote_and_the_arrows_stay_on_the_results() {
        let mut app = app();
        let _ = app.update(Message::Past(vec![
            "invoice 2025".into(),
            "invoices scan".into(),
        ]));
        let _ = app.update(Message::QueryChanged("inv".into()));
        let _ = app.update(Message::Key(Press::Tab));
        let _ = app.update(Message::Key(Press::Down));
        assert!(
            app.line.cycle.is_some(),
            "the arrows move in the results, not the suggestions"
        );
        assert_eq!(app.line.text, "invoice 2025");
        let _ = app.update(Message::QueryChanged("invoice 2025 ".into()));
        assert!(app.line.cycle.is_none());
        let _ = app.update(Message::Key(Press::Esc));
        assert_eq!(
            app.line.text, "",
            "Esc clears once nothing is being stepped through"
        );
    }

    #[test]
    fn the_right_arrow_and_a_click_take_a_suggestion() {
        let mut app = app();
        let _ = app.update(Message::Past(vec![
            "invoice 2025".into(),
            "invoices scan".into(),
        ]));
        let _ = app.update(Message::QueryChanged("inv".into()));
        let _ = app.update(Message::TakeGhost);
        assert_eq!(app.line.text, "invoice 2025");
        assert!(app.line.cycle.is_none());
        let _ = app.update(Message::QueryChanged("inv".into()));
        let _ = app.update(Message::TakeChoice(1));
        assert_eq!(app.line.text, "invoices scan");
    }

    #[test]
    fn a_lone_filter_name_once_written_goes_on_to_its_values() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("report :e".into()));
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.line.text, "report ext:");
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.line.text, "report ext:pdf");
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.line.text, "report ext:docx");
        // A space makes the value a token, as typing it would.
        let _ = app.update(Message::QueryChanged("report ext:docx ".into()));
        assert_eq!(words(&app), ["ext:docx"]);
    }

    #[test]
    fn with_nothing_to_suggest_tab_still_swaps_the_readings_and_shift_tab_does_nothing() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("zebra".into()));
        assert!(app.line.offer().is_none());
        let _ = app.update(Message::Key(Press::ShiftTab));
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.line.text, "zebra");
        assert!(app.line.cycle.is_none());
    }

    #[test]
    fn esc_closes_a_menu_then_clears_words_then_filters() {
        let mut app = app();
        app.line.text = "notes".into();
        app.line.filters = vec![Filter::parse("type:code").unwrap()];
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        assert!(app.menu.is_some());
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.menu.is_none());
        assert_eq!(app.line.text, "notes");
        let _ = app.update(Message::Key(Press::Esc));
        assert_eq!(
            (app.line.text.as_str(), app.file_type()),
            ("", Some(FileType::Code))
        );
        let _ = app.update(Message::Key(Press::Esc));
        assert_eq!(app.file_type(), None);
    }

    #[test]
    fn in_the_summon_window_esc_with_nothing_left_puts_it_away() {
        let mut app = app();
        app.summon = true;
        app.line.text = "notes".into();
        app.line.filters = vec![Filter::parse("type:code").unwrap()];
        let _ = app.update(Message::Key(Press::Esc));
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.dismiss, "words and filters go first");
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.dismiss);

        // The full window stays whatever Esc does.
        let mut full = crate::testing::app();
        let _ = full.update(Message::Key(Press::Esc));
        assert!(!full.dismiss);
    }

    #[test]
    fn typing_with_no_field_focused_goes_into_the_open_field() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("rep".into()));
        assert!(app.update(Message::TypeAhead("o".into())).units() >= 1);
        assert_eq!(app.line.text, "repo");
        // A space alone starts no search.
        let mut blank = self::app();
        let _ = blank.update(Message::TypeAhead(" ".into()));
        assert_eq!(blank.line.text, "");
        // With the actions menu open, typing goes into its search.
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        let _ = app.update(Message::TypeAhead("c".into()));
        assert_eq!(app.menu.as_ref().map(|m| m.query.as_str()), Some("c"));
        assert_eq!(app.line.text, "repo");
        let _ = app.update(Message::Key(Press::Esc));
        // Settings has no one field to type into.
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::TypeAhead("x".into()));
        assert_eq!(app.line.text, "repo");
    }

    #[test]
    fn the_clear_button_takes_the_words_and_leaves_the_filters() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("ext:pdf tax".into()));
        let filters = app.line.filters.len();
        assert!(
            filters > 0 && !app.line.text.is_empty(),
            "{:?}",
            app.line.text
        );
        let _ = app.update(Message::ClearWords);
        assert!(app.line.text.is_empty());
        assert_eq!(app.line.filters.len(), filters);
    }

    #[test]
    fn backspace_before_the_words_takes_back_the_last_token() {
        let mut app = app();
        for word in ["type:code", "dm:7d"] {
            let _ = app.update(Message::AddFilter(Filter::parse(word).unwrap()));
        }
        app.line.scope = Some("/r".into());
        let _ = app.update(Message::TakeBack);
        assert_eq!((&app.line.scope, app.line.filters.len()), (&None, 2));
        let _ = app.update(Message::TakeBack);
        assert_eq!(
            (app.line.text.as_str(), app.line.filters.len()),
            ("dm:7d", 1)
        );
        // Before other words it only goes.
        let _ = app.update(Message::TakeBack);
        assert_eq!(
            (app.line.text.as_str(), app.line.filters.len()),
            ("dm:7d", 0)
        );
    }

    #[test]
    fn tab_uses_a_saved_filter_only_while_picking_one() {
        let mut app = app();
        app.first.saved = store::default_saved();
        assert!(app.home());
        let _ = app.update(Message::Key(Press::Tab));
        assert!(app.line.filters.is_empty() && app.home());
        let _ = app.update(Message::QueryChanged("@big".into()));
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(words(&app), ["size:>100mb"]);
    }
}
