//! What a window does with each message, and what it is made with. The parts are in the modules.

mod copying;
pub(crate) mod drags;
pub mod finding;
mod first_view;
mod index_columns;
mod index_state;
mod inside_files;
mod keys;
pub(crate) mod known;
mod layout;
pub(crate) mod lead;
pub(crate) mod menus;
mod open;
mod pages;
pub(crate) mod pane;
mod photos;
pub(crate) mod removal;
mod rows;
mod search;
pub(crate) mod seen;
mod settings_page;
mod table;

use crate::*;
use appcore::actions::remember;
use iced::widget::Id;
use iced::Theme;

impl App {
    /// A window over `engine`: the summon window or the full one. Saved filters and the
    /// history are read from disk, so each window starts with what the other wrote.
    pub fn start(
        engine: Engine,
        summon: bool,
        theming: Theming,
        width: f32,
    ) -> (Self, Task<Message>) {
        let (app, search) = App::ready(engine, summon, theming, width, 0);
        let focus = operation::focus(app.query_id());
        (app, Task::batch([focus, search]))
    }

    /// [`App::start`] without taking the focus: for a window made ready while hidden. Focus
    /// operations reach every window. Its runs are numbered after `seq`, so that rows still on
    /// their way to a search this one replaces in the same window are not taken for its own.
    pub fn ready(
        engine: Engine,
        summon: bool,
        theming: Theming,
        width: f32,
        seq: u64,
    ) -> (Self, Task<Message>) {
        let mut app = App::blank(engine);
        app.seq = seq;
        app.live.store(seq, Ordering::Relaxed);
        app.theming = theming;
        app.tokens = tokens::palette(&theming.tokens());
        DARK_TEXT.store(theming.dark, std::sync::atomic::Ordering::Relaxed);
        app.width = width;
        app.list.touch = system::touch();
        app.list.touch_row = app.touch_row();
        app.summon = summon;
        app.store_dir = store::default_dir();
        let prefs = store::Prefs::load(app.store_dir.as_deref());
        app.merge_copies = prefs.merge_copies;
        app.answer_sums = prefs.answer_sums;
        app.run_commands = prefs.run_commands;
        app.find_pages = prefs.find_pages;
        app.welcome = !summon && !prefs.welcomed && app.store_dir.is_some();
        app.show_usage = prefs.show_usage;
        app.pane_width = prefs.pane_width;
        let layouts = app.ready_line(&prefs);
        app.set_table(prefs.table);
        app.line.text = std::env::var("DIZZY_QUERY").unwrap_or_default();
        app.absorb_filters();
        let search = app.search();
        startup::mark("app_new");
        (app, Task::batch([search, layouts]))
    }

    /// Read what the query line of a new window goes by: how the person has words matched, the
    /// keyboard layouts they may be typed on, whether it moves, and the saved filters.
    pub(crate) fn ready_line(&mut self, prefs: &store::Prefs) -> Task<Message> {
        self.engine.set_match_accents(prefs.accents);
        motion::set_wanted(prefs.animations);
        self.keyboards.two_layouts = prefs.two_layouts;
        self.keyboards.layout_ids.clone_from(&prefs.layouts);
        // Read off this thread: an X server far away answers slowly. A search that waits for
        // them runs again once they are read.
        let layouts = match layouts::known() {
            Some(layouts) => {
                self.keyboards.layouts = layouts;
                Task::none()
            }
            None => blocking(layouts::installed, Message::LayoutsRead),
        };
        self.set_pairs();
        self.reload_saved();
        if !self.saved_writable {
            self.first.saved.clear();
        }
        layouts
    }

    // Widget operations (focus, scroll) reach every window, so each window's widgets have
    // their own ids.
    pub fn query_id(&self) -> Id {
        self.id("query", "summon-query", "space-query")
    }

    /// The first view's list (the results are not a scrollable).
    pub fn results_id(&self) -> Id {
        self.id("results", "summon-results", "space-results")
    }

    /// The menu's scrolling entries.
    pub fn menu_list_id(&self) -> Id {
        self.id("menu-list", "summon-menu-list", "space-menu-list")
    }

    /// What the status panel says, above the speeds.
    pub fn status_scroll_id(&self) -> Id {
        self.id("status", "summon-status", "space-status")
    }

    /// The list of running programs.
    pub fn programs_id(&self) -> Id {
        self.id("programs", "summon-programs", "space-programs")
    }

    pub fn menu_query_id(&self) -> Id {
        self.id("menu-query", "summon-menu-query", "space-menu-query")
    }

    fn id(&self, full: &'static str, summon: &'static str, space: &'static str) -> Id {
        Id::new(match (self.summon, &self.space) {
            (true, _) => summon,
            (_, Some(_)) => space,
            _ => full,
        })
    }

    /// A window over `engine` with an empty query and nothing loaded.
    pub(crate) fn blank(engine: Engine) -> App {
        let rules = engine.settings();
        App {
            tokens: tokens::LIGHT,
            scale: None,
            status: engine.status(),
            reading: None,
            walk_clock: None,
            status_panel: None,
            counted: status::Counted::default(),
            engine,
            run: Run::default(),
            line: QueryLine::default(),
            order: Order::NEWEST,
            kept: engine::AttrSet::EMPTY,
            table: Table::default(),
            drag: None,
            list: list::List::default(),
            counts: None,
            look_inside: None,
            shown: None,
            markdown: Vec::new(),
            previews: Arc::default(),
            preview_seq: 0,
            photos: thumbs::Photos::default(),
            asking: None,
            preview_need: None,
            preview_at: None,
            finding: None,
            standing: pane::Standing::default(),
            pane_width: None,
            pane_drag: None,
            show_usage: true,
            merge_copies: false,
            answer_sums: true,
            run_commands: true,
            find_pages: true,
            lead: None,
            lead_left: false,
            lead_of: None,
            theming: Theming::default(),
            recording: None,
            welcome: false,
            group: known::Group::default(),
            usage: None,
            sampler: usage::Sampler::default(),
            usage_left: usage::QUIET,
            notice: None,
            notice_seq: 0,
            motion: motion::Motion::default(),
            glide: None,
            part_line: None,
            now: Instant::now(),
            changed: Shows::Nowhere,
            same: false,
            held: false,
            width: 1280.0,
            height: 800.0,
            keyboard: 0.0,
            window_height: 800.0,
            away: false,
            missed: false,
            index_use: None,
            memory_writes: 0,
            behind: false,
            owes_frame: false,
            drawn: None,
            comparing: false,
            rerun_began: None,
            rerun_took: Duration::ZERO,
            preview: None,
            page: false,
            back: None,
            menu: None,
            leaving: None,
            sheet_back: None,
            pointer: None,
            menu_waits: None,
            listed: None,
            in_listing: false,
            first: FirstView {
                saved: store::default_saved(),
                ..FirstView::default()
            },
            top: Vec::new(),
            top_at: None,
            top_fresh: false,
            top_window: None,
            moved: false,
            menu_usage: None,
            deleting: None,
            going: Vec::new(),
            pick: None,
            home_item: None,
            store_dir: None,
            saved_writable: true,
            last_click: None,
            keyed: false,
            seq: 0,
            live: Arc::default(),
            took: Arc::new(AtomicU64::new(u64::MAX)),
            space: None,
            procs: None,
            summon: false,
            dismiss: false,
            hotkey: desk::Hotkey {
                words: desk::DEFAULT_HOTKEY.into(),
                trouble: None,
            },
            programs_hotkey: desk::Hotkey::default(),
            win_key: None,
            start_at_login: None,
            autostart_trouble: None,
            shells_said: None,
            opening: false,
            settings_open: false,
            live_details: false,
            settings: settings::Settings::new(rules),
            settings_unsaid: Default::default(),
            keyboards: Keyboards::default(),
            readings: Readings::default(),
            shown_main_count: None,
            rows_seq: 0,
            keep_asked: None,
            copies_read: None,
            waiting: None,
            consented: None,
        }
    }

    /// The time animations begun now start from.
    fn tick(&mut self) -> Instant {
        self.tick_at(Instant::now())
    }

    /// One refresh of the screen before `now`: the frame drawn next then shows the first step,
    /// and not once more what was there before.
    pub(crate) fn tick_at(&mut self, now: Instant) -> Instant {
        self.now = now;
        now.checked_sub(motion::REFRESH).unwrap_or(now)
    }

    /// The summon window's content fades in from its bare surface as the window shows.
    pub fn appear(&mut self) {
        let now = self.tick();
        self.motion.appear.restart(false, now);
    }

    /// Whether an animation runs: the shell asks for frames only then.
    pub fn animating(&self) -> bool {
        // As last drawn, too (`now`): when the first frame is slower than the whole animation (a
        // phone bringing the window back to the front), the clock says it is over while the
        // screen still shows its start, a new filter token not yet visible.
        self.motion.running(Instant::now()) || self.motion.running(self.now) || self.glide.is_some()
    }

    /// A frame was drawn, and the next is drawn from what this leaves: all that moves is put
    /// where it is `at` this moment, the theme's colours move on, and a notice that faded out
    /// goes.
    pub fn frame(&mut self, at: Instant) -> Task<Message> {
        self.now = at;
        let glided = self.glide_on(at);
        // The list gives way to the pane, or takes its room back, as it slides.
        self.fit_list();
        self.ask_photos();
        let m = &mut self.motion;
        if !m.notice.state() && !m.notice.moving(at) && self.notice.is_some() {
            self.notice = None;
            m.notice = motion::Anim::new(true, motion::NOTICE);
        }
        if let Some((from, to)) = m.themes {
            if m.theme.moving(at) {
                self.tokens = from.blend(&to, m.theme.at(at));
            } else {
                self.tokens = to;
                m.themes = None;
            }
        }
        if glided {
            self.note_scroll();
            return self.fetch();
        }
        Task::none()
    }

    /// Say `text` until something replaces it: a trouble, which goes with the time of no message
    /// before it.
    pub(crate) fn say(&mut self, text: Option<String>) {
        self.notice = text;
        self.notice_seq += 1;
        self.motion.notice = motion::Anim::new(true, motion::NOTICE);
    }

    /// Say `text` in the status line for a few seconds: a done action that needs no answer
    /// ("Copied"). Lasting troubles stay until something replaces them (`say`).
    pub(crate) fn flash(&mut self, text: String) -> Task<Message> {
        // A notice replacing one that shows does not fade in again.
        let now = self.tick();
        if self.notice.is_none() {
            self.motion.notice.restart(false, now);
        } else {
            self.motion.notice.go(true, now);
        }
        self.notice = Some(text);
        self.notice_seq += 1;
        after(NOTICE_FOR, Message::NoticeGone(self.notice_seq))
    }

    /// Takes `message`, and notes in `changed` where what it changed shows.
    pub fn update(&mut self, message: Message) -> Task<Message> {
        let shows = message.shows();
        if !matches!(message, Message::SampleUsage | Message::IndexDisk(..)) {
            self.usage_left = usage::QUIET;
        }
        let old = self.is_old_news(&message);
        // One message may have others handled in turn, each of which speaks for itself.
        let around = std::mem::take(&mut self.same);
        let before = self.seen_before(&message);
        let within = self.comparing;
        self.comparing |= before.is_some();
        let mut task = self.handle(message);
        if let Some(preview) = self.fit_top() {
            task = Task::batch([task, preview]);
        }
        let find = self.follow_find();
        if find.units() > 0 {
            task = Task::batch([task, find]);
        }
        self.fit_list();
        self.ask_photos();
        self.comparing = within;
        if let Some(before) = before {
            self.same = self.seen_again(&before);
        }
        // What was owed stays so until a message is drawn.
        let same = std::mem::replace(&mut self.same, around) || old;
        if std::mem::take(&mut self.held) && !within {
            self.changed = self.changed.max(Shows::Soon);
            self.owes_frame = true;
        } else if !same && !within {
            self.changed = self.changed.max(shows);
            self.owes_frame = false;
            self.drawn = None;
        }
        task
    }

    /// The message being handled changed nothing that shows, itself: no window is drawn for it.
    /// Where that is wrong, the window shows what was until something else draws it.
    pub(crate) fn same(&mut self) -> Task<Message> {
        self.same = true;
        Task::none()
    }

    /// Whether a search begun now is likely to have its first results within [`HOLD`]: what was
    /// typed is then drawn with them, in one frame. In a frame of its own, it would take the
    /// screen's next refresh, and the results the one after.
    fn results_are_quick(&self) -> bool {
        let quick = Duration::from_micros(self.took.load(Ordering::Relaxed)) < HOLD;
        quick && self.space.is_none() && self.procs.is_none()
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        if self.drag.is_some() && drags::waits(&message) {
            return self.same();
        }
        match message {
            Message::Together(all) => {
                if let Some(began) = self.rerun_began.take() {
                    self.rerun_took = began.elapsed();
                }
                let mut tasks = Vec::with_capacity(all.len());
                for m in all {
                    tasks.push(self.update(m));
                }
                self.same = true;
                return Task::batch(tasks);
            }
            Message::QueryChanged(q) => {
                // Typing keeps what Tab wrote in, and the suggestions start over from it.
                self.line.cycle = None;
                // As the search before this one was.
                let quick = self.results_are_quick();
                let run = self.seq;
                let search = self.set_text(q);
                self.held = quick && self.seq != run && self.run.handle.is_some();
                return search;
            }
            Message::TypeAhead(typed) => return self.type_ahead(&typed),
            Message::Past(past) => self.line.past = past,
            Message::TakeGhost => {
                if let Some(text) = self.line.take_ghost() {
                    return self.take(text);
                }
            }
            Message::TakeChoice(i) => {
                if let Some(text) = self.line.take_choice(i) {
                    return self.take(text);
                }
            }
            Message::SwapReading => return self.swap_reading(),
            Message::Side { seq, items, count } => return self.side_came(seq, items, count),
            Message::SetAnimations(on) => {
                motion::set_wanted(on);
                if let Some(dir) = &self.store_dir {
                    // Not saved only means the choice lasts until the app closes.
                    keep_switch(dir, store::PREF_ANIMATIONS, on);
                }
            }
            Message::SetTwoLayouts(on) => return self.set_two_layouts(on),
            Message::PickLayout(id) => return self.pick_layout(id),
            Message::ClearQuery => return self.clear_query(),
            Message::Asked(ask) => return self.asked(ask),
            Message::GiveUpPick(id) => {
                system::give_up(id);
                return self.asked(system::Ask::PickOver(id));
            }
            Message::ClearWords => return self.clear_words(),
            Message::AddFilter(f) => return self.add_filter(f),
            Message::RemoveFilter(kind) => {
                if self.line.filters.iter().any(|f| f.kind == kind) {
                    self.line.filters.retain(|f| f.kind != kind);
                    return self.search_line();
                }
            }
            Message::ClearFilters => {
                self.line.filters.clear();
                return self.search_line();
            }
            Message::TakeBack => return self.take_back(),
            Message::ApplySaved(i) => return self.apply_saved(i),
            Message::SaveAs(name) => return self.save_as(name),
            Message::RemoveSaved(i) => return self.remove_saved(i),
            Message::HomeClick(i) => return self.click_home(i),
            Message::HomeMenu(i) => return self.home_menu(i),
            Message::MenuWaited(i) => {
                if self.menu_waits.take_if(|w| *w == i).is_some() && self.first.at == i {
                    return self.open_context_menu();
                }
            }
            Message::HomeItem(path, item) => return self.home_item_came(path, item),
            Message::OpenPath(path) => return self.open_path(path, String::new()),
            Message::OpenOther(path) => return self.open_other(path),
            Message::Speed(s) => self.engine.set_speed(s),
            Message::Order(o) => return self.set_order(o),
            Message::SortBy(column) => return self.set_order(self.order.clicked(column)),
            Message::Select(i) => {
                self.note_moved();
                self.set_top_at(None);
                self.list.select(i);
                return self.load_preview();
            }
            Message::Click(i) if self.list.is_header(i) => return self.click_header(i),
            Message::Click(i) if self.list.is_offer(i) => return self.search_inside(),
            Message::Click(i) if self.list.is_inside_header(i) => {
                self.note_moved();
                self.set_top_at(None);
                self.list.select(i);
                return self.toggle_known();
            }
            Message::Click(i) => return self.click(i),
            Message::TopClick(k) => return self.click_top(k),
            Message::TopMenu(k) => return self.menu_for_top(k),
            Message::ListedClick(path, dir) => return self.click_listed(&path, dir),
            Message::ListedMenu(path, dir) => return self.menu_for_listed(&path, dir),
            Message::ToggleCopies(i) => return self.toggle_copies(i),
            Message::Copies {
                seq,
                at,
                path,
                items,
                again,
            } => return self.copies_came(seq, at, path, items, again),
            Message::RowMenu(i) => return self.menu_for_row(i),
            Message::Move(d) => return self.move_selection(d),
            // While a shortcut is recorded, keys are the shortcut, not commands; Esc stops.
            Message::Key(Press::Esc) if self.recording.is_some() => self.recording = None,
            Message::Key(_) if self.recording.is_some() => {}
            Message::Key(Press::Esc) if self.drag.is_some() => {
                self.give_up_drag();
                if let Some(f) = &mut self.finding {
                    f.focused = false;
                }
                // Esc also took focus from the field: give it back.
                return self.to_query();
            }
            Message::RecordHotkey(which) => self.recording = which,
            Message::AskFiles => system::ask_files(),
            Message::DismissWelcome => {
                self.welcome = false;
                if let Some(dir) = &self.store_dir {
                    // Not saved only means it shows again next time.
                    keep_pref(dir, store::PREF_WELCOMED, "done");
                }
            }
            // Settings is a page of the full window.
            Message::OpenSettings | Message::OpenSettingsAt(_)
                if self.summon || self.space.is_some() =>
            {
                return Task::done(Message::Shell(ForShell::InFull(Box::new(message))))
            }
            Message::OpenSettingsAt(section) => {
                let open = self.update(Message::OpenSettings);
                let jump = self.update(Message::Settings(settings::Msg::Page(
                    settings::Page::Jump(section),
                )));
                return Task::batch([open, jump]);
            }
            Message::HotkeyPressed(words) => {
                let Some(which) = self.recording.take() else {
                    return Task::none();
                };
                let set = ForShell::SetHotkey(which, Some(words));
                return Task::done(Message::Shell(set));
            }
            Message::Key(key) => return self.press(key),
            Message::Open
            | Message::Reveal
            | Message::CopyPath
            | Message::CopyName
            | Message::Act(_)
                if self.listed.is_some() =>
            {
                return self.act_on_subject(message)
            }
            Message::Open if self.home() => return self.activate_home(),
            Message::Open if self.on_lead() => return self.use_lead(),
            Message::CopyPath if self.on_lead() => return self.copy_lead(),
            Message::UseLead => return self.use_lead(),
            Message::CopyLead => return self.copy_lead(),
            Message::RollAgain => return self.roll_again(),
            Message::Open if self.top_at.is_none() && self.list.is_header(self.list.selected) => {
                self.toggle_section();
                self.list.reveal();
            }
            Message::Open
                if self.top_at.is_none() && self.list.is_inside_header(self.list.selected) =>
            {
                return self.toggle_known();
            }
            Message::Open if self.top_at.is_none() && self.enter_looks_inside() => {
                return self.search_inside();
            }
            Message::Open if self.asks_to_read() => return self.read_anyway(),
            Message::Open
            | Message::Reveal
            | Message::CopyPath
            | Message::CopyName
            | Message::Act(_) => return self.act_on_subject(message),
            Message::ToBin | Message::AskDelete => {
                if let Some(row) = self.subject().map(|i| i.row.clone()) {
                    return match message {
                        Message::ToBin => self.take_away(row, false),
                        _ => self.ask_delete(row, None),
                    };
                }
            }
            Message::Delete(row) => {
                self.deleting = None;
                return self.take_away(*row, true);
            }
            Message::StillGoing(path, for_good) => self.still_going(&path, for_good),
            Message::TakenAway(row, taken) => return self.taken_away(*row, taken),
            Message::TopHits { seq, hits } => return self.top_hits_came(seq, hits),
            Message::Similar { seq, items } => {
                if seq == self.seq {
                    self.list.set_similar(items);
                }
            }
            Message::Suggested(items) => {
                // Another entry may be on the line now: a second click there opens nothing.
                if items != self.first.suggested {
                    self.last_click = None;
                }
                self.first.suggested = items;
                return self.load_home_item();
            }
            Message::Remember(r) => {
                let Some(path) = self.usage_target() else {
                    return Task::none();
                };
                let engine = self.engine.clone();
                return finishing(move || remember(&engine, &path, r), Message::Remembered);
            }
            Message::MenuUsage(path, used) => return self.menu_usage_came(path, used),
            Message::Remembered(said) => {
                let gone = self.flash(said);
                return Task::batch([gone, self.rerun()]);
            }
            Message::OpenDone(acted) => {
                self.opening = false;
                return self.update(Message::Acted(acted));
            }
            Message::Acted(Acted::Notice(n)) => self.say(n),
            Message::Acted(Acted::Revealed) => {
                self.notice = None;
                self.dismiss = self.summon;
            }
            Message::Acted(Acted::Opened(_)) => {
                self.notice = None;
                self.dismiss = self.summon;
                return self.suggest();
            }
            Message::Acted(Acted::Flash(words)) => {
                self.notice = None;
                return self.flash(words);
            }
            Message::Acted(Acted::Copy(what, text)) => {
                let gone = self.flash(format!("Copied the {what}"));
                return Task::batch([iced::clipboard::write(text), gone]);
            }
            Message::OpenMenu(kind) => {
                if self.menu.as_ref().is_some_and(|m| m.kind == kind) {
                    return self.close_menu();
                }
                return self.open_menu(kind);
            }
            Message::CloseMenu => return self.close_menu(),
            Message::NoticeGone(seq) => return self.notice_gone(seq),
            // Chosen in a menu or by a key: up to the shell.
            Message::Shell(_) => return Task::done(message),
            Message::SearchIn(_) | Message::SearchFilesIn(_) if self.space.is_some() => {
                return Task::done(Message::Shell(ForShell::InFull(Box::new(message))))
            }
            Message::Space(m) => return self.space_update(m),
            Message::Procs(m) => return self.programs_update(m),
            Message::MenuQuery(_) if self.asks_of_program() || self.deleting.is_some() => {}
            Message::MenuQuery(q) => {
                if let Some(m) = &mut self.menu {
                    m.query = data::without_direction_controls(&q).into_owned();
                    m.at = 0;
                    return self.menu_into_view();
                }
            }
            Message::MenuScrolled(y) => {
                if let Some(m) = &mut self.menu {
                    m.scroll = y;
                }
            }
            Message::MenuPage(page) => return self.menu_page(page),
            Message::MenuBack => return self.menu_back(),
            Message::SheetGone => {
                self.leaving = None;
                if !self.status_open() {
                    self.status_panel = None;
                }
            }
            Message::IndexColumn(column) => return self.index_column(column),
            Message::HeaderMenu(column) => return self.open_header_menu(column),
            Message::Table(change) => return self.change(change),
            Message::TableGrab(grip, at) => return self.grab(grip, at),
            Message::TableDrag(by) => {
                if !self.drag_by(by) {
                    return self.same();
                }
            }
            Message::MenuRun(i) => return self.menu_run(i),
            // A phone's page opens and closes for this entry alone; the setting stays as it was
            // for a wider window.
            Message::TogglePreview if self.paged() => {
                self.page = !self.page;
                self.back = None;
            }
            // The page follows the gesture only with nothing over it: Back closes a menu, the
            // find line or the settings (drawn in the page's place, which stays set under them) first.
            Message::BackSwipe(backswipe::Back::Moving {
                progress,
                from_left,
            }) => {
                let over = self.menu.is_some() || self.settings_open;
                let finding = self.finding.as_ref().is_some_and(|f| f.focused);
                let bare = self.page_shown() && !over && !finding;
                self.back = bare.then_some((progress, from_left));
                // A sheet goes down a little with it, but not from a page of a menu, where Back
                // leads to the menu's first entries.
                let first = self.menu.as_ref().is_some_and(|m| m.page.is_none());
                self.sheet_back = first.then_some(progress);
            }
            Message::BackSwipe(backswipe::Back::Cancelled) => {
                self.back = None;
                self.sheet_back = None;
            }
            // Drawn as it was let go until the Back key that follows closes the page.
            Message::BackSwipe(backswipe::Back::Committed) => {}
            Message::TogglePreview => return self.toggle_preview(),
            Message::SearchIn(folder) => {
                self.line.scope = Some(folder);
                self.line.text.clear();
                return Task::batch([self.search_line(), operation::focus(self.query_id())]);
            }
            Message::SearchFilesIn(folder) => {
                self.line.scope = Some(folder);
                self.line.text.clear();
                let inside = Filter::inside();
                // There already, it is the search that goes by the folder.
                let search = match self.line.filters.contains(&inside) {
                    true => self.search_line(),
                    false => self.add_filter(inside),
                };
                return Task::batch([search, operation::focus(self.query_id())]);
            }
            Message::ClearScope => {
                self.line.scope = None;
                return self.search_line();
            }
            Message::Rows {
                seq,
                offset,
                items,
                asked,
                more,
            } => return self.rows_came(seq, offset, items, asked, more),
            Message::Tick => {
                let settings = self.tick_settings();
                if !(self.tick_reading() | settings) {
                    return self.same();
                }
            }
            Message::StopReading => return self.stop_reading(),
            Message::ReadAnyway => return self.read_anyway(),
            Message::Quotes { seq, offset, lines } if seq == self.seq => {
                let words = self.run.handle.as_ref().map(|h| h.query().content.clone());
                let words = words.unwrap_or_default();
                self.list.put_quotes(offset, lines, &words);
                return self.fetch();
            }
            Message::Quotes { .. } => return self.same(),
            Message::Known { look, took, found } => return self.known_came(look, took, found),
            Message::FollowKnown(look) => return self.look_again(look),
            Message::MoreKnown {
                shown,
                offset,
                items,
            } => return self.more_known(shown, offset, items),
            Message::KnownLines { shown, lines, last } => {
                return self.known_lines(shown, lines, last)
            }
            Message::ShowKnown => return self.show_known(),
            Message::Slow { seq, offer } => {
                if seq == self.seq {
                    self.run.slow = offer;
                }
            }
            Message::NotNow => {
                self.run.slow = None;
                inside_files::NOT_NOW.store(true, Ordering::Relaxed);
            }
            Message::KeepReady(folder, on) => return self.keep_ready(folder, on),
            Message::KeepFolder(folder, share) => return self.keep_folder(folder, share),
            Message::SearchInside => return self.search_inside(),
            Message::Inside { seq, files } => {
                if seq == self.seq {
                    self.inside_counted(files);
                }
            }
            Message::StatusRefresh => return self.refresh_status(),
            Message::PlaceCounts(c) => self.counted.came(c, Instant::now()),
            Message::SampleUsage => {
                if !usage::shows(self) {
                    return self.same();
                }
                self.usage_left = self.usage_left.saturating_sub(1);
                let before = self.usage;
                let task = self.sample_usage();
                // The first reading after a pause has no share yet: the last one stays till then.
                if let (Some(now), Some(before)) = (&mut self.usage, before) {
                    now.cpu = now.cpu.or(before.cpu);
                }
                if self.usage.as_ref().map(usage::words) == before.as_ref().map(usage::words) {
                    let _ = self.same();
                }
                return task;
            }
            Message::Kept { seq } => {
                if seq == self.seq {
                    return self.fetch();
                }
            }
            Message::QuickCount { seq, count } => {
                if seq == self.seq && self.readings.main_count.is_none() {
                    if let engine::Count::AtMost(n) = count {
                        self.run.count_bound = Some(n);
                    }
                }
            }
            Message::Counts { seq, counts } => return self.counts_came(seq, counts),
            Message::Preview(seq, p) => return self.preview_came(seq, p),
            Message::PaneWaited(hold) => return self.pane_waited(hold),
            Message::PreviewLines(first, last) => return self.preview_lines(first, last),
            Message::PreviewMore => return self.preview_more(),
            Message::PreviewSheet(i) => return self.preview_sheet(i),
            Message::CopyText(selected) => return self.copy_text(selected),
            Message::Find(m) => return self.find(m),
            Message::OpenLink(url) => return self.open_link(url),
            Message::PaneGrab => self.grab_pane(),
            Message::PaneDrag(by) => {
                if !self.drag_pane(by) {
                    return self.same();
                }
            }
            Message::EngineChanged => {
                let said = crate::bar::state(self).2;
                let drawn = self.drawn.take().unwrap_or_else(|| self.seen());
                let task = self.engine_changed();
                // The window runs its query again and shows what changed, the status with it, when
                // the results come (one message, `App::rerun_quietly`): drawing now too would draw
                // the old results again. The disk space window waits a while before it follows a
                // change, so it draws now, but only where its status says something else.
                self.same = match self.space {
                    Some(_) => crate::bar::state(self).2 == said,
                    // Minimized, it draws all it missed as it comes back.
                    None => task.units() > 0 || self.away,
                };
                self.drawn = self.same.then_some(drawn);
                return task;
            }
            Message::Wheel(delta) => return self.wheel(delta, Instant::now()),
            Message::ListSize(size) => {
                self.give_up_list_row();
                self.list.height = size.height;
                self.list.scroll_by(0.0);
                return self.fetch();
            }
            Message::BarOver(over) => self.list.bar_over = over,
            Message::BarPress(y) => {
                self.list.bar_press(y);
                self.note_scroll();
                return self.fetch();
            }
            Message::BarDrag(y) => {
                let was = self.list.scroll;
                self.list.bar_drag(y);
                self.same = self.list.scroll == was;
                self.note_scroll();
                return self.fetch();
            }
            Message::BarRelease => return self.bar_release(),
            Message::OpenSettings => return self.open_settings(),
            Message::IndexDisk(bytes, need) => return self.index_disk_came(bytes, need),
            Message::SharesRead(shares) => self.settings.shares = Some(shares),
            Message::LayoutsRead(layouts) => {
                self.keyboards.layouts = layouts;
                // Search again if the pair changed.
                if self.set_pairs() {
                    return self.search();
                }
            }
            Message::CloseSettings => {
                self.settings_open = false;
                self.recording = None;
                self.count_inside();
                return operation::focus(self.query_id());
            }
            Message::Settings(m) => return self.settings_said(m),
            Message::ShellsSaid(said) => self.shells_said = Some(said),
            Message::StartsAtLogin(state, trouble) => {
                self.start_at_login = state;
                self.autostart_trouble = trouble;
            }
            Message::Keyboard(height) => {
                self.keyboard = height;
                return self.update(Message::Resized(self.window_size()));
            }
            Message::Resized(size) => return self.resized(size),
            Message::LiveDetails(open) => self.live_details = open,
            Message::Noop => return self.same(),
            Message::RightPress(p) => self.pointer = Some(Anchor { x: p.x, y: p.y }),
        }
        Task::none()
    }

    /// Notice `seq` has stood its time.
    pub(crate) fn notice_gone(&mut self, seq: u64) -> Task<Message> {
        if seq == self.notice_seq {
            // It fades out, then goes (`frame`); with motion off, at once.
            let now = self.tick();
            self.motion.notice.go(false, now);
            if !self.motion.notice.moving(now) {
                self.notice = None;
                self.motion.notice = motion::Anim::new(true, motion::NOTICE);
            }
        }
        Task::none()
    }

    /// Paint in another theme or look; `blend` blends the colours over a moment (a window that
    /// shows). A shown preview is loaded again in the other theme: code colours follow it.
    pub fn paint(&mut self, theming: Theming, blend: bool) -> Task<Message> {
        let turned = self.theming.dark != theming.dark;
        self.theming = theming;
        let to = tokens::palette(&theming.tokens());
        DARK_TEXT.store(theming.dark, std::sync::atomic::Ordering::Relaxed);
        let now = self.tick();
        if blend && motion::on() && to != self.tokens {
            self.motion.themes = Some((self.tokens, to));
            self.motion.theme.restart(false, now);
            // Its theme from now on; the colours follow frame by frame (`frame`).
            self.tokens = self.tokens.blend(&to, self.motion.theme.at(self.now));
        } else {
            self.motion.themes = None;
            self.tokens = to;
        }
        if self.shown.is_some() && turned {
            return self.load_preview();
        }
        self.space_colours()
    }

    pub fn theme(&self) -> Theme {
        if self.tokens.dark {
            Theme::Dark
        } else {
            Theme::Light
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    #[test]
    fn an_animation_over_before_its_first_frame_still_gets_its_last() {
        let mut app = app();
        let _ = app.update(Message::Asked(pick(1, &["image/*"])));
        let began = app.now;
        // No frame came until long after it: the clock alone would call it done.
        while app.motion.running(Instant::now()) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.motion.running(began) && app.animating());
        let _ = app.frame(Instant::now());
        assert!(!app.animating());
    }

    #[test]
    fn each_window_has_its_own_widget_ids() {
        let (full, mut summon) = (app(), app());
        summon.summon = true;
        assert_ne!(full.query_id(), summon.query_id());
        assert_ne!(full.results_id(), summon.results_id());
        assert_ne!(full.menu_query_id(), summon.menu_query_id());
    }

    #[test]
    fn a_menu_eases_in_and_the_window_stops_asking_for_frames_after() {
        let mut app = app();
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        assert!(app.animating(), "frames while the menu comes in");
        let later = Instant::now() + motion::MENU * 3;
        let _ = app.frame(later);
        assert!(!app.motion.running(later));
    }

    #[test]
    fn the_summon_window_fades_in_as_it_shows_and_then_asks_for_no_frames() {
        let mut app = app();
        assert!(
            !app.motion.appear.moving(Instant::now()),
            "nothing to fade at rest"
        );
        app.appear();
        assert!(app.animating(), "frames while the content comes in");
        assert!(app.motion.appear.at(app.now) < 0.5, "it starts veiled");
        let later = Instant::now() + motion::APPEAR * 3;
        assert!(!app.motion.running(later));
    }

    #[test]
    fn a_notice_fades_out_before_it_goes() {
        let mut app = app();
        let _ = app.update(Message::Acted(Acted::Copy("path", "x".into())));
        assert_eq!(app.notice.as_deref(), Some("Copied the path"));
        let seq = app.notice_seq;
        let _ = app.update(Message::NoticeGone(seq));
        // Still there while it fades.
        assert_eq!(app.notice.as_deref(), Some("Copied the path"));
        let _ = app.frame(Instant::now() + motion::NOTICE * 3);
        assert_eq!(app.notice, None);
        // A later notice is not taken away by an earlier one's time.
        let _ = app.update(Message::Acted(Acted::Copy("path", "y".into())));
        let _ = app.update(Message::Acted(Acted::Copy("path", "z".into())));
        let _ = app.update(Message::NoticeGone(app.notice_seq - 1));
        let _ = app.frame(Instant::now() + motion::NOTICE * 3);
        assert_eq!(app.notice.as_deref(), Some("Copied the path"));
    }

    #[test]
    fn the_theme_changes_at_once_and_its_colours_follow() {
        let mut app = app();
        let dark = Theming {
            dark: true,
            ..Theming::default()
        };
        let _ = app.paint(dark, true);
        assert!(app.tokens.dark && app.theme() == Theme::Dark);
        assert_ne!(app.tokens, tokens::DARK, "the colours are on their way");
        let _ = app.frame(Instant::now() + motion::THEME * 3);
        assert_eq!(app.tokens, tokens::DARK);
        // Unseen (the hidden summon window): at once.
        let _ = app.paint(Theming::default(), false);
        assert_eq!(app.tokens, tokens::LIGHT);
        // Another set, in the same theme, blends as well.
        let mut paper = Theming::default();
        paper.look.set = appcore::themes::Set::Paper;
        let _ = app.paint(paper, true);
        assert!(app.motion.themes.is_some() && !app.tokens.dark);
        let _ = app.frame(Instant::now() + motion::THEME * 3);
        assert_eq!(app.tokens, tokens::palette(&paper.tokens()));
    }

    #[test]
    fn f12_and_the_menu_hand_the_theme_to_the_shell_that_keeps_it() {
        // Flipping only this window's colours left prefs.tsv on the old theme, so dark
        // was lost at the next start. The shell takes the switch, saves it and repaints
        // every window; the app only asks.
        let mut app = app();
        assert_eq!(app.update(Message::Key(Press::F12)).units(), 1);
        assert!(!app.tokens.dark, "the shell switches it, not the app alone");
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        let at = app
            .shown_entries()
            .iter()
            .position(|e| matches!(e.msg, Message::Shell(ForShell::ToggleTheme)))
            .expect("the actions menu lists the theme");
        assert!(app.update(Message::MenuRun(at)).units() >= 1);
        assert!(!app.tokens.dark);
    }
}
