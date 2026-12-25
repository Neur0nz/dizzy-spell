//! The menus: what each lists, and opening, narrowing and closing them.

use crate::*;
use appcore::columns::ROW_HEIGHTS;

impl App {
    /// The entries of a menu, before its own field narrows them.
    pub fn menu_entries(&self, kind: MenuKind) -> Vec<Entry> {
        match kind {
            MenuKind::Item => self.entries_of_item(),
            MenuKind::Actions => self.window_entries(),
            MenuKind::Filter => self.filter_entries(),
            MenuKind::Save => self.save_entries(),
            MenuKind::Status => self.speed_entries(),
            MenuKind::Order => self.order_entries(),
            MenuKind::Columns => self.table_entries(),
            MenuKind::Title(column) => {
                let mut v = self.title_entries(column);
                v.push(self.columns_entry(Group::More));
                v
            }
        }
    }

    /// What can be done with what is selected: a file or folder, an answer, a saved filter or a
    /// running program; or the question that one of these asks first.
    fn entries_of_item(&self) -> Vec<Entry> {
        if let Some(row) = &self.deleting {
            return delete_entries(row);
        }
        // The settings screen hides the list: nothing to act on.
        if self.settings_open {
            return Vec::new();
        }
        let (mut v, question) = self.programs_entries();
        if question {
            return v;
        }
        let item = self.selected_item();
        v.extend(item.into_iter().flat_map(|i| self.item_entries(i)));
        v.extend(self.lead_entries());
        v.extend(self.saved_entries());
        v.extend(self.history_entries());
        // Explorer's own menu comes last, as in Explorer.
        v.sort_by_key(|e| e.group == Group::More);
        v
    }

    /// The orders the menus offer, each the way it is asked for first: the three asked for
    /// most, then those by the other columns that show.
    fn orders(&self) -> Vec<Order> {
        let shown = self.table_now().cells;
        self.order.offered(shown.iter().map(|c| c.column))
    }

    /// The Order menu: the column the results are ordered by is marked, and whether they run
    /// the other way is a line of its own.
    fn order_entries(&self) -> Vec<Entry> {
        let now = self.order;
        let most = [Order::NEWEST, Order::LARGEST, Order::A_TO_Z];
        let entry = |o: Order| {
            let group = if most.contains(&o) {
                Group::Order
            } else {
                Group::OrderBy
            };
            Entry::new(group, o.label(), Message::Order(o)).on(o.column == now.column)
        };
        let mut v: Vec<Entry> = self.orders().into_iter().map(entry).collect();
        let first = Order::by(now.column);
        v.push(
            Entry::new(Group::More, "Reverse", Message::Order(now.reversed()))
                .tick(now != first)
                .note(first.reversed().way()),
        );
        v.push(self.columns_entry(Group::More).with(Glyph::Columns));
        v
    }

    /// The columns the Columns menu lists, the table's first: all that the index has. A phone's
    /// rows always have the name, so there is nothing to say of it.
    pub(crate) fn menu_columns(&self) -> Vec<Column> {
        let ticked = &self.table.columns;
        let rest = Column::ALL.into_iter().filter(|c| !ticked.contains(c));
        let to = self.fitting_now();
        let all = ticked.iter().copied().chain(rest);
        all.filter(|&c| to.has(c) && !(to.phone && c == Column::Name))
            .collect()
    }

    /// What the Columns menu is called: a phone's rows have no columns.
    pub(crate) fn columns_title(&self) -> &'static str {
        if self.phone() {
            "Fields"
        } else {
            "Columns"
        }
    }

    /// The line of another menu that opens the Columns menu.
    fn columns_entry(&self, group: Group) -> Entry {
        let name = format!("{}\u{2026}", self.columns_title());
        Entry::new(group, name, Message::OpenMenu(MenuKind::Columns))
    }

    /// The Columns menu: each column, ticked or not, then the rest of what there is to the
    /// table; or one of its pages.
    fn table_entries(&self) -> Vec<Entry> {
        let Some(menu) = &self.menu else {
            return Vec::new();
        };
        let back = format!("‹ {}", self.columns_title());
        let back = Entry::new(Group::Back, back, Message::MenuBack).keys("Esc");
        match menu.page {
            Some(Page::Title(column)) => {
                let mut v = vec![back];
                v.extend(self.title_entries(column));
                return v;
            }
            Some(Page::RowHeight) => {
                let mut v = vec![back];
                v.extend(self.height_entries());
                return v;
            }
            Some(Page::Index(unfolded)) => {
                let mut v = vec![back];
                v.extend(self.lacked_entries(unfolded));
                return v;
            }
            Some(Page::Filter(_)) | None => {}
        }
        let (dropped, end) = (self.table_now().dropped, self.fitting_now().end());
        let mut v: Vec<Entry> = menu
            .columns
            .iter()
            .map(|&c| {
                if c == Column::Name {
                    // It always shows, first: there is only its page to open.
                    let page = Message::MenuPage(Page::Title(c));
                    let e = Entry::new(Group::Columns, c.facts().title, page);
                    return e.keys(PAGE_KEY).with(Glyph::Pin);
                }
                let on = self.table.columns.contains(&c);
                let toggle = Message::Table(Change::Toggle(c));
                let e = Entry::new(Group::Columns, c.facts().title, toggle).tick(on);
                let place = if dropped.contains(&c) {
                    "Hidden, no room"
                } else if end == Some(c) {
                    // Ticked or not: the results are ordered by it, or by the name.
                    "On the right"
                } else {
                    ""
                };
                e.note(place).keys(if on { PAGE_KEY } else { "" })
            })
            .collect();
        v.extend(self.lacked_entry());
        let change = |group, name, change| Entry::new(group, name, Message::Table(change));
        if system::touch() {
            v.extend([("Normal", false), ("Large", true)].map(|(name, large)| {
                let e = change(Group::Height, name, Change::Large(large));
                e.on(large == self.table.large).with(Glyph::RowHeight)
            }));
        } else {
            v.push(
                Entry::new(
                    Group::Table,
                    "Row height",
                    Message::MenuPage(Page::RowHeight),
                )
                .note(pixels(self.table.row))
                .keys(PAGE_KEY)
                .with(Glyph::RowHeight),
            );
        }
        if !self.phone() {
            let header = change(Group::Table, "Header row", Change::Header);
            v.push(header.tick(self.table_pane().header));
        }
        let new = self.changes_nothing(Change::Reset);
        let reset = if self.phone() {
            "Reset fields"
        } else {
            "Reset table"
        };
        let reset = change(Group::Table, reset, Change::Reset);
        v.push(reset.with(Glyph::Reset).off(new));
        v
    }

    /// The heights the rows can have, the one they have marked; last, one that a drag gave them.
    fn height_entries(&self) -> Vec<Entry> {
        let now = self.table.row;
        let entry = |name, h| {
            let e = Entry::new(Group::RowHeight, name, Message::Table(Change::Rows(h)));
            e.note(pixels(h)).on(h == now)
        };
        let mut v: Vec<Entry> = ROW_HEIGHTS.iter().map(|&(n, h)| entry(n, h)).collect();
        if !v.iter().any(|e| e.on) {
            v.push(entry("As dragged", now));
        }
        v
    }

    /// What can be done with one column: its two orders, its width, its place. On a phone it has
    /// no width, and its place is one in a line under the name.
    fn title_entries(&self, column: Column) -> Vec<Entry> {
        let first = Order::by(column);
        let order = |o: Order| {
            let e = Entry::new(Group::Order, o.title(), Message::Order(o));
            e.on(o == self.order)
        };
        let change = |group, name, change| {
            let e = Entry::new(group, name, Message::Table(change));
            e.off(self.changes_nothing(change))
        };
        let mut v = vec![order(first), order(first.reversed())];
        if self.phone() {
            v.extend([
                change(Group::Place, "Earlier", Change::Move(column, -1)),
                change(Group::Place, "Later", Change::Move(column, 1)),
            ]);
            return v;
        }
        let nudge = |wider| Change::Nudge { column, wider };
        v.extend([
            change(Group::Width, "Fit to contents", Change::Fit(column)),
            change(Group::Width, "Wider", nudge(true)),
            change(Group::Width, "Narrower", nudge(false)),
        ]);
        // The name is always the first column.
        if column != Column::Name {
            v.extend([
                change(Group::Place, "Move left", Change::Move(column, -1)),
                change(Group::Place, "Move right", Change::Move(column, 1)),
                change(Group::Place, "Hide column", Change::Hide(column)),
            ]);
        }
        v
    }

    /// What can be done with the answer to a sum or a command, while it has the selection.
    fn lead_entries(&self) -> Vec<Entry> {
        if self.settings_open || !self.on_lead() {
            return Vec::new();
        }
        if self.command().is_some() {
            let run = Entry::new(Group::Open, "Run in a terminal", Message::UseLead);
            let copy = Entry::new(Group::Copy, "Copy the command", Message::CopyLead);
            return vec![
                run.keys("Enter").with(Glyph::Terminal),
                copy.keys("Ctrl C").with(Glyph::Copy),
            ];
        }
        let copy = Entry::new(Group::Copy, "Copy the answer", Message::CopyLead);
        let mut v = vec![copy.keys("Enter").with(Glyph::Copy)];
        if self.rolls() {
            let roll = Entry::new(Group::Copy, "Roll again", Message::RollAgain);
            v.push(roll.keys("Tab").with(Glyph::Reset));
        }
        v
    }

    /// What can be done with the saved filter highlighted in the first view.
    fn saved_entries(&self) -> Vec<Entry> {
        let shows = self.home() && self.space.is_none() && !self.settings_open;
        let Some(Home::Saved(i)) = self.home_line().filter(|_| shows) else {
            return Vec::new();
        };
        let name = &self.first.saved[i].name;
        vec![
            Entry::new(
                Group::Saved,
                format!("Search with @{name}"),
                Message::ApplySaved(i),
            )
            .keys("Enter")
            .with(Glyph::Search),
            Entry::new(
                Group::Remove,
                format!("Remove @{name}"),
                Message::RemoveSaved(i),
            )
            .with(Glyph::Trash),
        ]
    }

    /// What can be done with a file or folder.
    fn item_entries(&self, item: &Item) -> Vec<Entry> {
        let mut v = Vec::new();
        let row = &item.row;
        // In the disk space window, Enter goes into a folder.
        let into = self.space.is_some() && row.is_dir;
        if into {
            let go = Message::Space(space::Msg::Go(row.path.clone()));
            let entry = Entry::new(Group::Open, "Go into folder", go).keys("Enter");
            v.push(entry.with(Glyph::Space));
        }
        let keys = if into { "" } else { "Enter" };
        // A folder opens here while a file is chosen for another app.
        let open = if self.pick.is_some() && !row.is_dir {
            "Choose this file"
        } else {
            "Open"
        };
        v.push(
            Entry::new(Group::Open, open, Message::Open)
                .keys(keys)
                .with(Glyph::Open),
        );
        v.extend(procs::entry_of(row));
        // The file manager's deeds this system has, for a file or folder (an
        // app's launcher has none: it is not a file to hand around).
        let deeds = if engine::apps::is_launcher(&row.path) {
            system::Deeds::default()
        } else {
            system::deeds()
        };
        if deeds.open_with && !row.is_dir {
            v.push(
                Entry::new(
                    Group::Open,
                    "Open with\u{2026}",
                    Message::Act(Action::OpenWith),
                )
                .with(Glyph::OpenWith),
            );
        }
        // An app with no file too, unlike the deeds above.
        if system::deeds().run_as_admin && !row.is_dir && system::elevates(&row.path) {
            let run = Message::Act(Action::RunAsAdmin);
            v.push(
                Entry::new(Group::Open, "Run as administrator", run)
                    .keys("Ctrl Shift Enter")
                    .with(Glyph::Admin),
            );
        }
        v.push(
            Entry::new(Group::Open, "Show in folder", Message::Reveal)
                .keys("Ctrl Enter")
                .with(Glyph::Folder),
        );
        let (name, inside) = if row.is_dir {
            ("Search inside this folder", row.path.clone())
        } else {
            ("Search in its folder", row.folder.clone())
        };
        v.push(Entry::new(Group::Open, name, Message::SearchIn(inside)).with(Glyph::Search));
        v.extend(procs::entry_using(row));
        let chosen = row.is_dir.then(crate::inside::chosen).flatten();
        let keep = chosen.and_then(|c| super::inside_files::keep_words(&c, &row.path));
        if let Some((words, on)) = keep {
            let keep = Message::KeepReady(row.path.clone(), on);
            v.push(Entry::new(Group::Open, words, keep).with(Glyph::LookInside));
        }
        if row.is_dir && space::offered() && self.space.is_none() {
            v.push(
                Entry::new(
                    Group::Open,
                    "Show disk space",
                    Message::Shell(ForShell::OpenSpace(Some(row.path.clone()), String::new())),
                )
                .with(Glyph::Space),
            );
        }
        // A group of copies, or one of its copies shown under it.
        let at = self.list.selected;
        let shown = self.top_at.is_none()
            && self.list.open_at() == Some(self.list.exact_index(at))
            && (self.list.is_copy(at) || item.copies > 1);
        if self.top_at.is_none() && (item.copies > 1 || shown) {
            let name = if shown {
                "Hide copies".to_string()
            } else {
                format!("Show {} copies", item.copies)
            };
            v.push(Entry::new(Group::Open, name, Message::ToggleCopies(at)).with(Glyph::Copy));
        }
        if deeds.share && !row.is_dir {
            v.push(
                Entry::new(Group::Open, "Share\u{2026}", Message::Act(Action::Share))
                    .with(Glyph::Share),
            );
        }
        if deeds.copy_file {
            v.push(
                Entry::new(Group::Copy, "Copy", Message::Act(Action::CopyFile))
                    .with(Glyph::CopyFile),
            );
        }
        v.push(
            Entry::new(Group::Copy, "Copy path", Message::CopyPath)
                .keys("Ctrl C")
                .with(Glyph::Copy),
        );
        v.push(
            Entry::new(Group::Copy, "Copy name", Message::CopyName)
                .keys("Ctrl Shift C")
                .with(Glyph::Text),
        );
        if deeds.terminal {
            let name = if row.is_dir {
                "Open terminal here"
            } else {
                "Open terminal in its folder"
            };
            v.push(
                Entry::new(Group::File, name, Message::Act(Action::Terminal)).with(Glyph::Terminal),
            );
        }
        if deeds.properties {
            v.push(
                Entry::new(Group::File, "Properties", Message::Act(Action::Properties))
                    .with(Glyph::Properties),
            );
        }
        // Nothing goes at once from the disk space window: it is set aside first.
        let aside = self.space.as_ref();
        if let Some(w) = aside.filter(|_| deeds.trash) {
            let held = w.tray.holds(&row.path);
            if held == Some(true)
                || held.is_none() && w.tray.offers(&row.path) && w.indexed(&row.path)
            {
                let words = match held {
                    Some(_) => "Do not delete",
                    None => "Set aside to delete",
                };
                let toggle = Message::Space(space::Msg::Tray(tray::Msg::Toggle));
                v.push(
                    Entry::new(Group::Delete, words, toggle)
                        .keys("Del")
                        .with(Glyph::Trash),
                );
            }
        }
        if deeds.trash && aside.is_none() {
            v.push(
                Entry::new(
                    Group::Delete,
                    format!("Move to the {}", system::TRASH),
                    Message::Act(Action::Trash),
                )
                .with(Glyph::Trash),
            );
        }
        if deeds.delete && !row.is_dir {
            v.push(
                Entry::new(Group::Delete, "Delete\u{2026}", Message::AskDelete).with(Glyph::Trash),
            );
        }
        if deeds.more_options {
            v.push(
                Entry::new(
                    Group::More,
                    "More options",
                    Message::Act(Action::MoreOptions),
                )
                .with(Glyph::More),
            );
        }
        v
    }

    /// What the history keeps of the selected entry, to change.
    fn history_entries(&self) -> Vec<Entry> {
        if self.space.is_some() || self.usage_target().is_none() {
            return Vec::new();
        }
        let key = engine::key_of_text(&self.readings.list_typed(&self.line.text).join(" "));
        let words = (!self.home() && !key.is_empty()).then_some(key.as_str());
        let history = menu::history_entries(self.menu_usage.as_ref(), words);
        let all = history.into_iter();
        all.map(|e| e.map(Message::Remember)).collect()
    }

    /// The Actions menu: what the window itself does, whatever is selected in it.
    fn window_entries(&self) -> Vec<Entry> {
        let mut v = Vec::new();
        // High in the list: the summon window is short.
        if self.summon {
            v.push(
                Entry::new(
                    Group::Window,
                    "Open full Dizzy Spell",
                    Message::Shell(ForShell::OpenFull),
                )
                .keys("Ctrl O")
                .with(Glyph::Window),
            );
        }
        if space::offered() && self.space.is_none() && !self.settings_open {
            // What a search found, by size: its words, filters and folder.
            let query = self.line.full();
            let found = self.procs.is_none() && !self.no_search();
            if found && !query.trim().is_empty() && !self.home() {
                let lens = Message::Shell(ForShell::OpenSpace(self.line.scope.clone(), query));
                let name = "Disk space of these results";
                let e = Entry::new(Group::View, name, lens);
                v.push(e.with(Glyph::Space));
            }
            v.push(
                Entry::new(
                    Group::View,
                    "Disk space",
                    Message::Shell(ForShell::OpenSpace(None, String::new())),
                )
                .keys("Ctrl Shift D")
                .with(Glyph::Space),
            );
        }
        if procs::offered() && self.procs.is_none() && !self.settings_open {
            v.push(procs::entry());
        }
        let page = self.space.as_ref().and_then(|w| w.offers_drive());
        if let Some((words, msg)) = page {
            let e = Entry::new(Group::View, words, msg);
            v.push(e.with(Glyph::Space));
        }
        let tidy = self.space.as_ref().map(|w| w.offers_tidy());
        for (words, msg) in tidy.into_iter().flatten() {
            let e = Entry::new(Group::CleanUp, words, msg);
            v.push(e.with(Glyph::Trash));
        }
        let preview = if self.preview_on() {
            "Hide preview"
        } else {
            "Show preview"
        };
        // Neither the disk space window nor the running programs have a preview or an order of
        // files.
        let files = self.space.is_none() && self.procs.is_none();
        // A phone's page opens with a tap on a row, and closes with its arrow.
        if files && !(system::touch() && self.paged()) {
            v.push(
                Entry::new(Group::View, preview, Message::TogglePreview)
                    .keys("Ctrl I")
                    .with(Glyph::Preview),
            );
        }
        let list = files && !self.settings_open;
        if !self.settings_open && !system::touch() && self.procs.is_none() {
            v.push(
                Entry::new(
                    Group::View,
                    "Filter\u{2026}",
                    Message::OpenMenu(MenuKind::Filter),
                )
                .keys("Ctrl F")
                .with(Glyph::Filter),
            );
        }
        if list && system::touch() {
            // The filters and the status have buttons in sight at all times; what a keyboard
            // finds here by typing would bury the rest of a sheet nobody types in.
            let order = Message::OpenMenu(MenuKind::Order);
            let order = Entry::new(Group::View, "Order\u{2026}", order);
            v.push(order.note(self.order.label()).with(Glyph::Order));
            v.push(self.columns_entry(Group::View).with(Glyph::Columns));
        } else if list {
            let mut orders = self.orders();
            if !orders.contains(&self.order) {
                orders.push(self.order);
            }
            v.extend(orders.into_iter().map(|o| {
                Entry::new(
                    Group::View,
                    format!("Order: {}", o.label()),
                    Message::Order(o),
                )
                .on(o == self.order)
                .with(Glyph::Order)
            }));
            let reversed = self.order.reversed();
            let e = Entry::new(Group::View, "Reverse the order", Message::Order(reversed));
            v.push(e.note(reversed.way()).with(Glyph::Order));
            v.push(self.columns_entry(Group::View).with(Glyph::Columns));
            v.push(
                Entry::new(
                    Group::View,
                    "Index status",
                    Message::OpenMenu(MenuKind::Status),
                )
                .with(Glyph::Properties),
            );
        }
        let theme = if self.tokens.dark {
            "Light theme"
        } else {
            "Dark theme"
        };
        let theme_glyph = if self.tokens.dark {
            Glyph::Light
        } else {
            Glyph::Dark
        };
        v.push(
            Entry::new(Group::View, theme, Message::Shell(ForShell::ToggleTheme))
                .keys("F12")
                .with(theme_glyph),
        );
        if !self.summon {
            v.push(
                Entry::new(Group::Settings, "Open settings", Message::OpenSettings)
                    .keys("Ctrl ,")
                    .on(self.settings_open)
                    .with(Glyph::Settings),
            );
        }
        v
    }

    /// The Filter menu: each kind with its value, or a kind's choices.
    fn filter_entries(&self) -> Vec<Entry> {
        let page = self.menu.as_ref().and_then(|m| m.page);
        if let Some(Page::Filter(p)) = page {
            // A way back for the pointer; the keyboard has Esc.
            let back =
                Entry::new(Group::Choices(p), "‹ All filters", Message::MenuBack).keys("Esc");
            return std::iter::once(back)
                .chain(self.filter_choices(p))
                .collect();
        }
        let mut v: Vec<Entry> = self
            .filter_kinds()
            .map(|p| {
                let current = self
                    .line
                    .filters
                    .iter()
                    .find(|f| f.kind == p)
                    .map(|f| f.value());
                let unset = if p == Kind::Inside { "names" } else { "" };
                Entry::new(
                    Group::FilterBy,
                    p.name(),
                    Message::MenuPage(Page::Filter(p)),
                )
                .keys(p.syntax())
                .on(current.is_some())
                .note(current.unwrap_or(unset.into()))
            })
            .collect();
        // With a folder, back to everywhere; with none, `in:` in the query, for its name.
        let (folder, typed) = (&self.line.scope, self.line.text.trim_end());
        let choose = match folder {
            Some(_) => Message::ClearScope,
            None if typed.is_empty() => Message::QueryChanged("in:".into()),
            None => Message::QueryChanged(format!("{typed} in:")),
        };
        let shown = |f: &PathBuf| f.display().to_string();
        // The disk space window's is the one it shows.
        if self.space.is_none() {
            v.push(
                Entry::new(Group::FilterBy, "In folder", choose)
                    .keys("in:")
                    .note(folder.as_ref().map_or("Everywhere".into(), shown))
                    .on(folder.is_some()),
            );
        }
        for (i, saved) in self.first.saved.iter().enumerate() {
            v.push(
                Entry::new(
                    Group::Saved,
                    format!("@{}", saved.name),
                    Message::ApplySaved(i),
                )
                .note(saved.described()),
            );
        }
        // Saving needs a word, a filter or a folder; with none, the line would only
        // lead to "Nothing to save yet".
        if !self.line.to_save().is_empty() || self.line.scope.is_some() {
            v.push(
                Entry::new(
                    Group::Save,
                    "Save this search…",
                    Message::OpenMenu(MenuKind::Save),
                )
                .keys("Ctrl S"),
            );
        }
        v
    }

    /// The Save menu below its first line (`shown_entries`): the filters saved.
    fn save_entries(&self) -> Vec<Entry> {
        let mut v = Vec::new();
        for (i, saved) in self.first.saved.iter().enumerate() {
            v.push(
                Entry::new(
                    Group::Replace,
                    format!("@{}", saved.name),
                    Message::SaveAs(saved.name.clone()),
                )
                .note(saved.described()),
            );
            v.push(Entry::new(
                Group::Remove,
                format!("Remove @{}", saved.name),
                Message::RemoveSaved(i),
            ));
        }
        // Replacing comes before removing.
        v.sort_by_key(|x| x.group == Group::Remove);
        v
    }

    /// The speeds, while the first index or a catch-up runs: not for a share's rescan behind
    /// the live index, which `follow_walk` does not see end, so a speed chosen for it would
    /// outlast it; and a rescan that starts and ends between reads would move the entries
    /// under the pointer.
    fn speed_entries(&self) -> Vec<Entry> {
        if !self.walking() {
            return Vec::new();
        }
        let now = self.engine.speed();
        Speed::ALL
            .iter()
            .map(|&s| {
                Entry::new(Group::Speed, s.label(), Message::Speed(s))
                    .note(s.detail().to_string())
                    .on(s == now)
            })
            .collect()
    }

    /// The kinds the Filter menu lists: nothing looks inside files where they are not read, nor
    /// in the disk space window, which cannot weigh what that finds.
    fn filter_kinds(&self) -> impl Iterator<Item = Kind> {
        let reads = self.engine.reads_files() && self.space.is_none();
        Kind::ALL
            .into_iter()
            .filter(move |&k| k != Kind::Inside || reads)
    }

    fn filter_choices(&self, page: Kind) -> impl Iterator<Item = Entry> {
        let all = menu::filter_choices(page, &self.line.filters, self.counts.as_ref());
        let choose =
            move |f: Option<Filter>| f.map_or(Message::RemoveFilter(page), Message::AddFilter);
        all.into_iter().map(move |e| e.map(choose))
    }

    /// The open menu's entries, narrowed by what is typed in its field (matching an entry's
    /// name or its group). What is typed can also be an entry of its own: a filter written in
    /// the query language, or the name to save the filters under.
    pub fn shown_entries(&self) -> Vec<Entry> {
        let Some(m) = &self.menu else {
            return Vec::new();
        };
        let typed = m.query.trim();
        let q = typed.to_lowercase();
        let mut first = Vec::new();
        match m.kind {
            MenuKind::Filter if !typed.is_empty() => {
                if let Some(f) = Filter::typed(typed) {
                    let (name, word) =
                        (format!("{} {}", f.kind.label(), f.value()), f.word.clone());
                    first.push(Entry::new(Group::Add, name, Message::AddFilter(f)).note(word));
                }
            }
            // The first line is always the one Enter saves with. Until there is a name it does
            // nothing, so Enter never replaces a saved filter the person did not pick.
            MenuKind::Save => {
                let name = typed.trim_start_matches('@').trim();
                first.push(if name.is_empty() {
                    Entry::new(Group::Save, "Type a name to save as", Message::Noop)
                } else {
                    let replaces = self
                        .first
                        .saved
                        .iter()
                        .any(|s| s.name.eq_ignore_ascii_case(name));
                    let save = Message::SaveAs(name.to_string());
                    Entry::new(Group::Save, format!("Save as @{name}"), save)
                        .keys("Enter")
                        .note(if replaces { "replaces it" } else { "" })
                });
            }
            _ => {}
        }
        // Typing in the Filter menu searches every kind's choices, not only the page shown.
        let all: Vec<Entry> = if m.kind == MenuKind::Filter && !q.is_empty() {
            self.filter_kinds()
                .flat_map(|p| self.filter_choices(p))
                .chain(
                    self.menu_entries(MenuKind::Filter)
                        .into_iter()
                        .filter(|e| e.group != Group::FilterBy),
                )
                .collect()
        } else {
            self.menu_entries(m.kind)
        };
        let narrowed = all.into_iter().filter(|e| e.matches(&q));
        // While naming, the list is for replacing or removing; typing a name does not hide it.
        if m.kind == MenuKind::Save {
            return first
                .into_iter()
                .chain(self.menu_entries(MenuKind::Save))
                .collect();
        }
        first.into_iter().chain(narrowed).collect()
    }

    pub(crate) fn open_menu(&mut self, kind: MenuKind) -> Task<Message> {
        // The table's menus open from the header wherever they are asked for; a phone has none.
        let table = matches!(kind, MenuKind::Columns | MenuKind::Title(_)) && !self.phone();
        let at = table.then(|| self.under_header(view::columns_menu(self)));
        self.open_menu_at(kind, at)
    }

    /// Open the menu of a right-click on the header, of `column` or of the whole table: under
    /// the header, where the pointer is along it.
    pub(crate) fn open_header_menu(&mut self, column: Option<Column>) -> Task<Message> {
        let kind = column.map_or(MenuKind::Columns, MenuKind::Title);
        match self.pointer.take() {
            Some(p) => self.open_menu_at(kind, Some(self.under_header(p.x))),
            None => self.open_menu(kind),
        }
    }

    /// The place `x` from the window's left on the header's lower edge, or, where it does not
    /// show, on the query line's. A menu open there stays as the header comes and goes.
    fn under_header(&self, x: f32) -> Anchor {
        Anchor {
            x,
            y: view::results_top(self),
        }
    }

    /// Open the selected entry's menu for a right-click: at the pointer, where the click was.
    pub(crate) fn open_context_menu(&mut self) -> Task<Message> {
        let at = self.pointer.take();
        self.open_menu_at(MenuKind::Item, at)
    }

    /// Open the selected entry's menu from the keyboard, if anything is selected.
    pub(crate) fn open_item_menu(&mut self) -> Task<Message> {
        let program = self.procs.as_ref().map(|w| w.selected().is_some());
        let there = program.unwrap_or_else(|| {
            self.usage_target().is_some() || !self.entries_of_item().is_empty()
        });
        if self.settings_open || !there {
            return Task::none();
        }
        self.drop_menu();
        self.open_menu(MenuKind::Item)
    }

    /// Open a menu; at `anchor` for a right-click, where it has no search field.
    fn open_menu_at(&mut self, kind: MenuKind, anchor: Option<Anchor>) -> Task<Message> {
        // What the history holds about the entry is read off this thread: the history is
        // behind a lock that ranking a search holds while it checks used items against the
        // index, which on a slow or sleeping share takes seconds, and reading it opens the
        // history file. Until it comes the history's entries read as for an entry with no
        // history (each still does what it says), and Forget is not offered.
        self.deleting = None;
        self.programs_menu();
        let usage = if kind == MenuKind::Item {
            self.menu_usage = None;
            self.usage_target().map_or_else(Task::none, |path| {
                let engine = self.engine.clone();
                blocking(
                    move || {
                        let used = engine.used_item(&path).map(Box::new);
                        (path, used)
                    },
                    |(path, used)| Message::MenuUsage(path, used),
                )
            })
        } else {
            Task::none()
        };
        // The sheet of the menu before this one, if it had one, is this one's. So is the list of
        // any menu closed just now, which may be scrolled down.
        let top = self.menu_to_top();
        self.leaving = None;
        self.sheet_back = None;
        self.menu = Some(Menu {
            kind,
            query: String::new(),
            at: 0,
            page: None,
            columns: self.menu_columns(),
            scroll: 0.0,
            anchor,
        });
        // A sheet moves by itself (`bottom_sheet`).
        let now = self.tick();
        if !self.menu.as_ref().is_some_and(|m| view::sheet(self, m)) {
            self.motion.menu.restart(false, now);
        }
        // A menu of choices starts on the one in use, one of actions on the first.
        if !matches!(kind, MenuKind::Item | MenuKind::Actions) {
            self.highlight_choice();
        }
        if kind == MenuKind::Status {
            self.status_panel = Some(status::Panel::default());
            return Task::batch([top, self.refresh_status()]);
        }
        let focus = match kind {
            // The soft keyboard would cover a sheet: the query's field lets go of it.
            MenuKind::Order if !system::touch() => Task::none(),
            MenuKind::Status => Task::none(),
            _ => operation::focus(self.menu_query_id()),
        };
        Task::batch([usage, top, focus])
    }

    /// Scroll the menu's entries to the first.
    fn menu_to_top(&self) -> Task<Message> {
        let top = iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: 0.0 };
        operation::scroll_to(self.menu_list_id(), top)
    }

    /// Highlight the open menu's choice in use, or its first entry past the way back. (The rows'
    /// height is what the menu is for only on a page of its own.)
    fn highlight_choice(&mut self) {
        let entries = self.shown_entries();
        let paged = self.menu.as_ref().is_some_and(|m| m.page.is_some());
        let on = entries
            .iter()
            .position(|e| e.on && (paged || e.group != Group::Height));
        let first = || entries.iter().position(|e| e.group != Group::Back);
        if let Some(m) = &mut self.menu {
            m.at = on.or_else(first).unwrap_or(0);
        }
    }

    /// Scroll the menu's entries so that the highlighted one shows, when they are taller
    /// than the room the window leaves them.
    pub(crate) fn menu_into_view(&mut self) -> Task<Message> {
        let at = self.menu.as_ref().map_or(0, |m| m.at);
        self.menu_line_into_view(at)
    }

    /// The same for entry `at`.
    fn menu_line_into_view(&mut self, at: usize) -> Task<Message> {
        let entries = self.shown_entries();
        let room = view::menu_list_room(self);
        let (top, bottom) = view::menu_entry_span(self, &entries, at);
        let Some(m) = self.menu.as_mut() else {
            return Task::none();
        };
        let to = if top < m.scroll {
            top
        } else if bottom > m.scroll + room {
            bottom - room
        } else {
            return Task::none();
        };
        m.scroll = to;
        operation::scroll_to(
            self.menu_list_id(),
            iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: to },
        )
    }

    pub(crate) fn close_menu(&mut self) -> Task<Message> {
        self.drop_menu();
        self.deleting = None;
        self.to_query()
    }

    /// The menu is closed. Where it was a sheet, that slides out of the window with what it
    /// showed, whatever the window does next.
    pub(crate) fn drop_menu(&mut self) {
        self.sheet_back = None;
        let entries = self.shown_entries();
        let Some(menu) = self.menu.take() else {
            return;
        };
        let slides = crate::motion::on() && view::sheet(self, &menu);
        self.leaving = slides.then(|| Leaving {
            entries,
            title: view::sheet_title(self, &menu),
            menu,
        });
    }

    /// What the history holds about the entry the menu is for.
    pub(crate) fn menu_usage_came(
        &mut self,
        path: PathBuf,
        used: Option<Box<UsedItem>>,
    ) -> Task<Message> {
        let open = self.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Item);
        if open && self.usage_target().as_ref() == Some(&path) {
            self.menu_usage = used.map(|u| *u);
        }
        Task::none()
    }

    /// Show a page of the open menu.
    pub(crate) fn menu_page(&mut self, page: Page) -> Task<Message> {
        let now = self.menu.as_ref().and_then(|m| m.page);
        if let (Some(Page::Index(was)), Page::Index(unfolded)) = (now, page) {
            return self.unfold(was, unfolded);
        }
        if let Some(m) = &mut self.menu {
            m.page = Some(page);
            m.query.clear();
        }
        self.highlight_choice();
        self.menu_anew()
    }

    /// Unfold the line of one of the columns that need indexing, or fold the one that `was`. The
    /// lines stay where they are scrolled to, but for what unfolded, which comes into view.
    fn unfold(&mut self, was: Option<Column>, unfolded: Option<Column>) -> Task<Message> {
        if let Some(m) = &mut self.menu {
            m.page = Some(Page::Index(unfolded));
        }
        let Some(column) = unfolded.or(was) else {
            return Task::none();
        };
        self.highlight_column(column);
        let under = self.menu.as_ref().map_or(0, |m| m.at + 1);
        let shows = unfolded.map_or_else(Task::none, |_| self.menu_line_into_view(under));
        // The line itself last: it stays in view where there is no room for both.
        shows.chain(self.menu_into_view())
    }

    /// Highlight the line of `column` in the open menu.
    pub(crate) fn highlight_column(&mut self, column: Column) {
        let mut entries = self.shown_entries().into_iter();
        let at = entries.position(|e| e.name == column.facts().title);
        if let (Some(at), Some(m)) = (at, &mut self.menu) {
            m.at = at;
        }
    }

    /// From a page back to the menu's first entries, on the one that led to it.
    pub(crate) fn menu_back(&mut self) -> Task<Message> {
        // The page may have moved its column.
        let columns = self.menu_columns();
        let lacks = usize::from(self.lacked_entry().is_some());
        if let Some(m) = &mut self.menu {
            m.columns = columns;
            m.query.clear();
            m.at = match m.page.take() {
                Some(Page::Filter(kind)) => Kind::ALL.iter().position(|&k| k == kind),
                Some(Page::Title(column)) => m.columns.iter().position(|&c| c == column),
                // The line after the columns, and the one after that where it is there.
                Some(Page::Index(_)) => Some(m.columns.len()),
                Some(Page::RowHeight) => Some(m.columns.len() + lacks),
                None => None,
            }
            .unwrap_or(0);
        }
        self.menu_anew()
    }

    /// The open menu has other entries: they show from the first, or as far down as the
    /// highlighted one needs, and typing goes to the menu's field again, from which Esc or a
    /// click took the focus.
    fn menu_anew(&mut self) -> Task<Message> {
        let was = self.menu.as_mut().map(|m| std::mem::take(&mut m.scroll));
        let mut scroll = self.menu_into_view();
        if was.is_some_and(|y| y > 0.0) {
            scroll = self.menu_to_top().chain(scroll);
        }
        Task::batch([scroll, operation::focus(self.menu_query_id())])
    }

    /// Do what entry `i` of the open menu says.
    pub(crate) fn menu_run(&mut self, i: usize) -> Task<Message> {
        let Some(entry) = self.shown_entries().into_iter().nth(i) else {
            return Task::none();
        };
        if entry.off {
            return Task::none();
        }
        // The menu stays open to ask; it has no field to focus (a phone's keyboard
        // would rise for it).
        let asks = match &entry.msg {
            Message::AskDelete => true,
            Message::Procs(m) if self.procs.as_ref().is_some_and(|w| w.hasty(m)) => {
                return Task::none()
            }
            Message::Procs(procs::Msg::Ask(deed, about)) => procs::asks_first(*deed, about),
            _ => false,
        };
        if asks {
            return self.update(entry.msg);
        }
        if matches!(
            entry.msg,
            Message::MenuPage(_) | Message::MenuBack | Message::IndexColumn(_) | Message::Noop
        ) {
            // The menu stays open; a click on the entry took focus from its field.
            let run = self.update(entry.msg);
            return Task::batch([run, operation::focus(self.menu_query_id())]);
        }
        if let Message::Table(change) = entry.msg {
            if change.keeps_menu() {
                // The next press of a key is about the line just clicked.
                if let Some(m) = &mut self.menu {
                    m.at = i;
                }
                return self.change(change);
            }
        }
        // From a column's menu to the table's, in the same place.
        let anchor = self.menu.as_ref().and_then(|m| m.anchor);
        if let (Message::OpenMenu(kind), Some(at)) = (&entry.msg, anchor) {
            return self.open_menu_at(*kind, Some(at));
        }
        // Nor does the query's field take the focus between two sheets.
        if let Message::OpenMenu(kind @ MenuKind::Columns) = entry.msg {
            return self.open_menu(kind);
        }
        let close = self.close_menu();
        Task::batch([close, self.update(entry.msg)])
    }
}

/// The key that opens a page of the Columns menu, beside each line that has one, and the one that
/// goes to what a line has unfolded. A touch screen shows them as arrows to tap.
pub(crate) const PAGE_KEY: &str = "→";
pub(crate) const FOLD_KEY: &str = "↓";

/// The page that key opens from the line `e`: what the line itself opens, or, where it is a
/// ticked column, the column's.
pub(crate) fn page_of(e: &Entry) -> Option<Page> {
    match (&e.msg, e.tick) {
        // Unfolded: the key has nothing more to open, and folding is not what it is for.
        (Message::MenuPage(Page::Index(None)), _) if e.open.is_some() => None,
        (&Message::MenuPage(page), _) => Some(page),
        (&Message::Table(Change::Toggle(column)), Some(true)) => Some(Page::Title(column)),
        _ => None,
    }
}

/// "28 px".
pub(crate) fn pixels(h: f32) -> String {
    format!("{h} px")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;
    use crate::view::testing::{table_window, touch_window};

    /// Android's Delete asks first, in the menu, with the no highlighted; only the yes
    /// deletes, and only the file asked about.
    #[test]
    fn delete_asks_first_and_deletes_only_the_file_asked_about() {
        let dir = testkit::TempDir::new();
        let paths: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("f{i}.txt"))).collect();
        for p in &paths {
            std::fs::write(p, b"x").unwrap();
        }
        let mut app = app();
        let rows: Vec<Row> = paths
            .iter()
            .map(|p| row(&p.display().to_string()))
            .collect();
        let _ = app.update(page(&app, 0, rows.clone(), false));
        let _ = app.update(Message::Click(1));
        let _ = app.update(Message::OpenMenu(MenuKind::Item));
        let _ = app.update(Message::AskDelete);
        let names: Vec<String> = app.shown_entries().iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, ["Delete for good", "Cancel"]);
        assert_eq!(app.menu.as_ref().map(|m| m.at), Some(1), "on the no");
        assert_eq!(app.deleting.as_ref().map(|r| &r.path), Some(&paths[1]));
        // Enter keeps the file and closes the menu; it opens again as it was.
        let _ = app.update(Message::Key(Press::Enter));
        assert!(app.menu.is_none() && app.deleting.is_none());
        assert!(paths[1].exists());
        let _ = app.update(Message::OpenMenu(MenuKind::Item));
        assert!(app.shown_entries().iter().any(|e| e.name == "Open"));
        // Esc (Android's Back) is a no as well.
        let _ = app.update(Message::AskDelete);
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.menu.is_none() && app.deleting.is_none());
        // The yes carries the file it was asked about, whatever is selected by then.
        let _ = app.update(Message::OpenMenu(MenuKind::Item));
        let _ = app.update(Message::AskDelete);
        let yes = app.shown_entries().remove(0).msg;
        let Message::Delete(r) = yes else {
            panic!("the yes deletes");
        };
        assert_eq!(r.path, paths[1]);
        assert_eq!(
            act(Action::Delete, &r),
            Acted::Flash("Deleted f1.txt".into())
        );
        assert!(!paths[1].exists() && paths[0].exists() && paths[2].exists());
        // A folder is not deleted, nor offered.
        let sub = dir.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let mut folder = row(&sub.display().to_string());
        folder.is_dir = true;
        let Acted::Notice(Some(n)) = act(Action::Delete, &folder) else {
            panic!("a folder is refused");
        };
        assert!(n.contains("Folders"), "{n}");
        assert!(sub.exists());
    }

    /// A search with few matches is a small summon window, but not while a menu is open in it.
    #[test]
    fn the_summon_window_is_full_height_while_a_menu_is_open() {
        let mut app = app();
        app.summon = true;
        let small = app.summon_height();
        assert!(small < shell::SUMMON.height, "{small}");
        let _ = app.update(Message::OpenMenu(MenuKind::Order));
        assert!(app.menu.is_some());
        assert_eq!(app.summon_height(), shell::SUMMON.height);
    }

    /// The status opens the status panel, which offers the speeds while a walk runs; a speed
    /// chosen there goes to the engine, and back to Auto once the walk ends.
    #[test]
    fn the_speed_chosen_lasts_until_the_walk_ends() {
        let mut app = app();
        app.status = Status::Indexing { entries: 10 };
        app.follow_walk();
        let _ = app.update(Message::OpenMenu(MenuKind::Status));
        let entries = app.shown_entries();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Background", "Auto", "Fast"]);
        assert_eq!(
            app.menu.as_ref().map(|m| m.at),
            Some(1),
            "Auto is highlighted"
        );
        assert!(
            app.walk_line().starts_with("10 found"),
            "{}",
            app.walk_line()
        );
        let _ = app.update(Message::MenuRun(2));
        assert_eq!(app.engine.speed(), Speed::Fast);
        assert!(app.menu.is_none());

        let _ = app.update(Message::OpenMenu(MenuKind::Status));
        app.status = Status::Ready {
            entries: 10,
            unsaved: None,
        };
        app.follow_walk();
        assert_eq!(app.engine.speed(), Speed::Auto);
        assert!(app.menu.is_some(), "the status panel stays open");
        assert!(
            app.shown_entries().is_empty(),
            "the speeds go with the walk"
        );
        assert!(app.walk_clock.is_none());
    }

    #[test]
    fn typing_in_a_menu_narrows_it_and_enter_runs_the_highlighted_entry() {
        let mut app = app();
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        let _ = app.update(Message::MenuQuery("cod".into()));
        let names: Vec<String> = app.shown_entries().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Code"]);
        let _ = app.update(Message::Key(Press::Enter));
        assert!(app.menu.is_none());
        assert_eq!(app.file_type(), Some(FileType::Code));

        // Arrows move inside an open menu, not through the results.
        let _ = app.update(page(&app, 0, rows(5), false));
        let _ = app.update(Message::OpenMenu(MenuKind::Order));
        let at = app.menu.as_ref().unwrap().at;
        assert_eq!(app.shown_entries()[at].name, Order::NEWEST.label());
        let _ = app.update(Message::Key(Press::Down));
        assert_eq!(app.list.selected, 0);
        let _ = app.update(Message::Key(Press::Enter));
        assert_eq!(app.order, Order::LARGEST);
    }

    /// The lines of `app`'s Order menu: a dot beside the one in use, a box beside one that is
    /// ticked or not, then the note.
    fn order_menu(app: &mut App) -> Vec<String> {
        let _ = app.update(Message::OpenMenu(MenuKind::Order));
        let entries = app.shown_entries();
        let _ = app.update(Message::CloseMenu);
        entries.iter().map(written).collect()
    }

    fn written(e: &Entry) -> String {
        let mark = match (e.on, e.tick) {
            (true, _) => "\u{2022} ",
            (_, Some(true)) => "[x] ",
            (_, Some(false)) => "[ ] ",
            _ => "",
        };
        let note = if e.note.is_empty() { "" } else { " | " };
        format!("{mark}{}{note}{}", e.name, e.note)
    }

    #[test]
    fn the_order_menu_marks_the_column_in_use_and_which_way() {
        let mut app = table_window(Table::default(), 1000.0);
        let folder = "By folder";
        let menu = ["\u{2022} Newest", "Largest", "A to Z", folder];
        assert_eq!(order_menu(&mut app)[..4], menu);
        let more = "Columns\u{2026}";
        assert_eq!(order_menu(&mut app)[4..], ["[ ] Reverse | Oldest", more]);
        let _ = app.update(Message::OpenMenu(MenuKind::Order));
        assert_eq!(app.menu.as_ref().map(|m| m.at), Some(0));
        // Reverse turns the order round, and is an order: the menu closes.
        let _ = app.update(Message::MenuRun(4));
        assert_eq!((app.order.label(), app.menu.is_none()), ("Oldest", true));
        assert_eq!(order_menu(&mut app)[..4], menu, "by the same column");
        assert_eq!(order_menu(&mut app)[4..], ["[x] Reverse | Oldest", more]);
        // The column's own line is its first way again.
        let _ = app.update(Message::OpenMenu(MenuKind::Order));
        let _ = app.update(Message::MenuRun(0));
        assert_eq!(app.order, Order::NEWEST);

        app.set_table(Table {
            columns: vec![Column::Name, Column::Type, Column::Extension],
            ..Table::default()
        });
        let _ = app.update(Message::SortBy(Column::Type));
        let _ = app.update(Message::SortBy(Column::Type));
        let menu = order_menu(&mut app);
        assert_eq!(
            menu[3..],
            [
                "\u{2022} By type",
                "By extension",
                "[x] Reverse | Z to A",
                more
            ]
        );
        // By a column that no longer shows: the results are in that order still.
        app.set_table(Table::default());
        assert_eq!(order_menu(&mut app)[3..5], [folder, "\u{2022} By type"]);
    }

    /// What the open menu lists, as `written`, with "(off)" after a line that does nothing now.
    fn listed(app: &App) -> Vec<String> {
        let entries = app.shown_entries();
        let line = |e: &Entry| written(e) + if e.off { " (off)" } else { "" };
        entries.iter().map(line).collect()
    }

    /// The highlighted line of the open menu.
    fn lit(app: &App) -> String {
        let at = app.menu.as_ref().expect("a menu is open").at;
        app.shown_entries()[at].name.clone()
    }

    /// Choose the line called `name` in the open menu, with a click.
    fn choose(app: &mut App, name: &str) {
        let entries = app.shown_entries();
        let at = entries.iter().position(|e| e.name == name);
        let at = at.unwrap_or_else(|| panic!("no {name:?} in {:?}", listed(app)));
        let _ = app.update(Message::MenuRun(at));
    }

    fn press(app: &mut App, keys: &[Press]) {
        for &key in keys {
            let _ = app.update(Message::Key(key));
        }
    }

    fn table_of(columns: &[Column]) -> Table {
        Table {
            columns: columns.to_vec(),
            ..Table::default()
        }
    }

    fn cells(app: &App) -> Vec<Column> {
        app.table_now().cells.iter().map(|c| c.column).collect()
    }

    #[test]
    fn the_columns_menu_lists_what_the_index_can_show_the_table_s_first() {
        let table = table_of(&[Column::Name, Column::Owner, Column::Size, Column::Folder]);
        let mut app = table_window(table, 1200.0);
        let rest = ["Row height | 28 px", "[x] Header row", "Reset table"];
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let columns = [
            "Name",
            "[x] Owner",
            "[x] Size",
            "[x] Folder",
            "[ ] Modified",
            "[ ] Type",
            "[ ] Extension",
            "[ ] Created",
            "[ ] Last opened",
            "[ ] Marks",
        ];
        assert_eq!(listed(&app), [&columns[..], &rest].concat());
        // Without what an index keeps only when asked to.
        app.kept = engine::AttrSet::EMPTY;
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        assert!(app.menu.is_none(), "its button closes it");
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let columns = [
            "Name",
            "[x] Size",
            "[x] Folder",
            "[ ] Modified",
            "[ ] Type",
            "[ ] Extension",
        ];
        let owner = usize::from(engine::Attributes::OWNER_INDEXED);
        let more = format!("{} more need indexing", 3 + owner);
        let all = [&columns[..], &[&more], &rest].concat();
        assert_eq!(listed(&app), all);
    }

    #[test]
    fn a_tick_changes_the_table_at_once_and_the_menu_stays_as_it_is() {
        let mut app = table_window(Table::default(), 1200.0);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let names = |app: &App| -> Vec<String> {
            let all = app.shown_entries().into_iter();
            all.map(|e| e.name).collect()
        };
        let before = names(&app);
        press(&mut app, &[Press::Down; 4]);
        assert_eq!(lit(&app), "Type");
        let first = [Column::Name, Column::Folder, Column::Size, Column::Modified];
        let more = [&first[..], &[Column::Type]].concat();
        for (key, shows) in [
            (Message::Key(Press::Enter), &more[..]),
            (Message::TypeAhead(" ".into()), &first),
            (Message::MenuRun(4), &more),
        ] {
            let said = format!("{key:?}");
            let _ = app.update(key);
            assert_eq!(cells(&app), shows, "{said}");
            assert_eq!(lit(&app), "Type", "{said}");
            assert_eq!(names(&app), before, "{said}");
        }
        // A click moves the highlight along, and no line moves as its column leaves its place.
        choose(&mut app, "Folder");
        assert_eq!((lit(&app), names(&app)), ("Folder".into(), before));
        assert_eq!(cells(&app)[1], Column::Size);
        // Opened anew, the table's columns are first again.
        press(&mut app, &[Press::Esc]);
        assert!(app.menu.is_none());
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let first = ["Name", "Size", "Modified", "Type", "Folder"];
        assert_eq!(names(&app)[..5], first);
    }

    #[test]
    fn a_ticked_column_without_room_says_so() {
        let mut app = table_window(Table::default(), 640.0);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let hidden = |app: &App| {
            let entries = app.shown_entries().into_iter();
            let hidden = entries.filter(|e| e.note == "Hidden, no room");
            hidden.map(|e| e.name).collect::<Vec<_>>()
        };
        assert!(hidden(&app).is_empty(), "{:?}", listed(&app));
        // The one just ticked is seated where it shows, and another goes for it, but not the one
        // the results are ordered by.
        choose(&mut app, "Created");
        assert!(cells(&app).contains(&Column::Created));
        assert_eq!(hidden(&app), ["Size"]);
    }

    /// For every column: its orders in its own words, then what a column can do, and nothing of
    /// a place for the name, which has one.
    #[test]
    fn the_title_menu_speaks_of_its_column() {
        let every = Table {
            columns: Column::ALL.to_vec(),
            ..Table::default()
        };
        let mut app = table_window(every, 1900.0);
        for (column, orders) in [
            (Column::Name, ["A to Z", "Z to A"]),
            (Column::Folder, ["A to Z", "Z to A"]),
            (Column::Size, ["Largest first", "Smallest first"]),
            (Column::Modified, ["Newest first", "Oldest first"]),
            (Column::Type, ["A to Z", "Z to A"]),
            (Column::Extension, ["A to Z", "Z to A"]),
            (Column::Created, ["Newest first", "Oldest first"]),
            (
                Column::Opened,
                ["Last opened first", "Longest unopened first"],
            ),
            (Column::Owner, ["A to Z", "Z to A"]),
            (Column::Marks, ["Marked first", "Marked last"]),
        ] {
            let _ = app.update(Message::HeaderMenu(Some(column)));
            let kind = app.menu.as_ref().map(|m| m.kind);
            assert_eq!(kind, Some(MenuKind::Title(column)));
            let entries = app.shown_entries();
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            let mut all = orders.to_vec();
            all.extend(["Fit to contents", "Wider", "Narrower"]);
            if column != Column::Name {
                all.extend(["Move left", "Move right", "Hide column"]);
            }
            all.push("Columns\u{2026}");
            assert_eq!(names, all, "{column:?}");
            let on: Vec<&str> = entries.iter().filter(|e| e.on).map(|e| &*e.name).collect();
            let sorted = column == Column::Modified;
            assert_eq!(on, if sorted { &orders[..1] } else { &[] }, "{column:?}");
        }
        // Each order is the one it says, and closes the menu.
        let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
        choose(&mut app, "Smallest first");
        assert_eq!((app.order.label(), app.menu.is_none()), ("Smallest", true));
        let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
        assert_eq!(lit(&app), "Smallest first");
    }

    /// Whatever the table and the window: a line about a column's width or place is greyed
    /// where choosing it would change nothing on screen, and only there.
    #[test]
    fn a_title_menu_s_line_is_off_when_it_would_change_nothing() {
        let tables = [
            Table::default(),
            table_of(&[Column::Name]),
            table_of(&[Column::Name, Column::Created, Column::Size, Column::Owner]),
            table_of(&Column::ALL),
        ];
        let (mut on, mut off) = (0, 0);
        for (table, width) in tables
            .iter()
            .flat_map(|t| [500.0, 700.0, 1000.0, 1900.0].map(|w| (t, w)))
        {
            for column in table.columns.clone() {
                let mut app = table_window(table.clone(), width);
                for _ in 0..12 {
                    let _ = app.update(Message::HeaderMenu(Some(column)));
                    for (i, e) in app.shown_entries().into_iter().enumerate() {
                        let Message::Table(change) = e.msg else {
                            continue;
                        };
                        if matches!(change, Change::Hide(_)) {
                            assert!(!e.off, "a column can always be hidden");
                            continue;
                        }
                        let (was, table) = (app.table_now(), app.table.clone());
                        let _ = app.update(Message::MenuRun(i));
                        let same = app.table_now() == was;
                        assert_eq!(e.off, same, "{change:?} of {:?} in {width}", table.columns);
                        if e.off {
                            assert_eq!(app.table, table);
                            off += 1;
                        } else {
                            on += 1;
                        }
                        app.set_table(table);
                        let _ = app.update(Message::HeaderMenu(Some(column)));
                    }
                    // On to a table changed some more.
                    let _ = app.update(Message::Table(Change::Nudge {
                        column,
                        wider: width > 600.0,
                    }));
                    let _ = app.update(Message::Table(Change::Move(column, -1)));
                }
            }
        }
        assert!(on > 500 && off > 500, "{on} on, {off} off");
    }

    #[test]
    fn wider_and_move_keep_the_title_menu_and_the_rest_close_it() {
        let mut app = table_window(Table::default(), 1200.0);
        let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
        let width = |app: &App| {
            let now = app.table_now();
            now.cells
                .iter()
                .find(|c| c.column == Column::Size)
                .unwrap()
                .w
        };
        assert_eq!(width(&app), 60.0);
        press(&mut app, &[Press::Down, Press::Down, Press::Down]);
        assert_eq!(lit(&app), "Wider");
        press(&mut app, &[Press::Enter, Press::Enter]);
        assert_eq!((width(&app), lit(&app).as_str()), (96.0, "Wider"));
        // As wide as it goes: the line is greyed under the highlight, and Enter does nothing.
        let table = app.table.clone();
        assert!(listed(&app).contains(&"Wider (off)".into()));
        press(&mut app, &[Press::Enter]);
        assert_eq!((&app.table, lit(&app).as_str()), (&table, "Wider"));
        choose(&mut app, "Move right");
        choose(&mut app, "Move left");
        choose(&mut app, "Move left");
        assert_eq!(cells(&app)[1], Column::Size);
        assert!(listed(&app).contains(&"Move left (off)".into()));
        choose(&mut app, "Fit to contents");
        assert!(app.menu.is_none());
        assert!(width(&app) < 96.0);
        let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
        choose(&mut app, "Hide column");
        assert!(app.menu.is_none());
        assert!(!app.table.columns.contains(&Column::Size));
    }

    /// The table's menus open on the header's lower edge, or where it would end, and one opened
    /// from another stays where that was.
    #[test]
    fn the_table_s_menus_open_under_the_header() {
        let mut app = table_window(Table::default(), 1200.0);
        let anchor = |app: &App| app.menu.as_ref().and_then(|m| m.anchor).unwrap();
        let at = |x: f32| Message::RightPress(iced::Point::new(x, 80.0));
        let _ = app.update(at(700.0));
        let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
        let under = view::results_top(&app);
        assert_eq!((anchor(&app).x, anchor(&app).y), (700.0, under));
        choose(&mut app, "Columns\u{2026}");
        let menu = app.menu.as_ref().unwrap();
        assert_eq!((menu.kind, menu.page), (MenuKind::Columns, None));
        assert_eq!((anchor(&app).x, anchor(&app).y), (700.0, under));
        // The menu does not follow the header that it takes away.
        choose(&mut app, "Header row");
        assert_eq!(anchor(&app).y, under);
        assert_eq!(view::results_top(&app), under - tokens::HEADER);
        let _ = app.update(Message::CloseMenu);
        // On the rest of the header.
        let _ = app.update(at(900.0));
        let _ = app.update(Message::HeaderMenu(None));
        let menu = app.menu.as_ref().unwrap();
        assert_eq!((menu.kind, anchor(&app).x), (MenuKind::Columns, 900.0));
        // From the other menus: under its button's place, the header there or not.
        for from in [MenuKind::Order, MenuKind::Actions] {
            let _ = app.update(Message::CloseMenu);
            let _ = app.update(Message::OpenMenu(from));
            choose(&mut app, "Columns\u{2026}");
            assert_eq!(anchor(&app).x, view::columns_menu(&app), "{from:?}");
            assert_eq!(anchor(&app).y, under - tokens::HEADER, "{from:?}");
        }
    }

    #[test]
    fn right_opens_a_page_of_the_columns_menu_and_left_goes_back() {
        let mut app = table_window(Table::default(), 1200.0);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let page = |app: &App| app.menu.as_ref().and_then(|m| m.page);
        for back in [Press::Left, Press::Backspace, Press::Esc] {
            press(&mut app, &[Press::CtrlHome, Press::Down, Press::Down]);
            press(&mut app, &[Press::Right]);
            assert_eq!(page(&app), Some(Page::Title(Column::Size)));
            assert_eq!(lit(&app), "Largest first", "past the way back");
            press(&mut app, &[back]);
            assert_eq!((page(&app), lit(&app).as_str()), (None, "Size"));
        }
        // Its lines are the title menu's, but for the way to the menu it is in.
        press(&mut app, &[Press::Right]);
        let names = listed(&app);
        assert_eq!(
            (&*names[0], &*names[1]),
            ("\u{2039} Columns", "Largest first")
        );
        assert_eq!(names.last().unwrap(), "Hide column");
        // Back on the column, where its move put it.
        choose(&mut app, "Move right");
        choose(&mut app, "\u{2039} Columns");
        assert_eq!(lit(&app), "Size");
        assert_eq!(
            listed(&app)[1..4],
            ["[x] Folder", "[x] Modified", "[x] Size"]
        );
        // A column that is not in the table has nothing to change.
        press(&mut app, &[Press::Down, Press::Right]);
        assert_eq!((page(&app), lit(&app).as_str()), (None, "Type"));
        let last = app
            .shown_entries()
            .iter()
            .position(|e| e.name == "Row height");
        app.menu.as_mut().unwrap().at = last.unwrap();
        press(&mut app, &[Press::Right]);
        assert_eq!(page(&app), Some(Page::RowHeight));
        press(&mut app, &[Press::Left]);
        assert_eq!(lit(&app), "Row height");
        // Left on the first entries does nothing, and Esc closes the menu.
        press(&mut app, &[Press::Left, Press::Backspace]);
        assert!(app.menu.is_some());
        press(&mut app, &[Press::Esc]);
        assert!(app.menu.is_none());
    }

    #[test]
    fn a_height_from_the_menu_keeps_the_rows_where_they_are() {
        let mut app = table_window(Table::default(), 1000.0);
        app.list.set_total(400);
        app.list.scroll = app.list.top(150);
        let heights = |app: &mut App| {
            let _ = app.update(Message::OpenMenu(MenuKind::Columns));
            let _ = app.update(Message::MenuPage(Page::RowHeight));
            listed(app)[1..].to_vec()
        };
        let menu = heights(&mut app);
        let all = [
            "Compact | 24 px",
            "\u{2022} Normal | 28 px",
            "Roomy | 36 px",
            "Tall | 44 px",
            "Large | 56 px",
        ];
        assert_eq!(menu, all);
        assert_eq!(lit(&app), "Normal");
        for (name, h) in ROW_HEIGHTS {
            choose(&mut app, name);
            assert_eq!((app.table.row, app.list.row), (h, h));
            assert_eq!(lit(&app), name, "the menu stays");
            assert_eq!(app.list.scroll, app.list.top(150), "{name}");
        }
        let _ = app.update(Message::CloseMenu);
        // One that a drag gave them is the last line, until another is chosen.
        let _ = app.update(Message::Table(Change::Rows(33.0)));
        let menu = heights(&mut app);
        assert_eq!((menu.len(), &*menu[5]), (6, "\u{2022} As dragged | 33 px"));
        assert_eq!(lit(&app), "As dragged");
        press(&mut app, &[Press::Esc]);
        assert_eq!(
            app.shown_entries()[app.menu.as_ref().unwrap().at].note,
            "33 px"
        );
        press(&mut app, &[Press::Right]);
        choose(&mut app, "Tall");
        assert_eq!(listed(&app).len(), 6);
    }

    #[test]
    fn each_window_has_a_switch_for_its_header_and_reset_undoes_it_all() {
        let mut app = table_window(Table::default(), 1000.0);
        app.summon = true;
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        assert_eq!(listed(&app).last().unwrap(), "Reset table (off)");
        choose(&mut app, "Header row");
        assert!(!app.header_shows() && app.menu.is_some());
        assert!(listed(&app).contains(&"[ ] Header row".into()));
        assert_eq!(
            (app.table.summon.header, app.table.full.header),
            (false, true)
        );
        app.summon = false;
        assert!(app.header_shows());
        assert!(listed(&app).contains(&"[x] Header row".into()));
        choose(&mut app, "Folder");
        let _ = app.update(Message::Table(Change::Rows(56.0)));
        choose(&mut app, "Reset table");
        assert_eq!((&app.table, app.list.row), (&Table::default(), tokens::ROW));
        assert!(app.menu.is_none());
    }

    #[test]
    fn a_hidden_column_still_orders_the_results() {
        let mut app = table_window(Table::default(), 1000.0);
        let _ = app.update(Message::SortBy(Column::Size));
        let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
        choose(&mut app, "Hide column");
        assert!(!cells(&app).contains(&Column::Size));
        assert_eq!(app.order, Order::LARGEST);
        let menu = order_menu(&mut app);
        assert_eq!(menu[1], "\u{2022} Largest");
    }

    /// Ctrl+K has a line for the order by each column that shows, found by its words, and one
    /// for the order in use whatever it is.
    #[test]
    fn the_actions_menu_orders_by_the_columns_that_show() {
        let mut app = table_window(Table::default(), 1000.0);
        let found = |app: &mut App, typed: &str| -> Vec<(String, bool)> {
            let _ = app.update(Message::OpenMenu(MenuKind::Actions));
            let _ = app.update(Message::MenuQuery(typed.into()));
            let entries = app.shown_entries();
            let _ = app.update(Message::CloseMenu);
            entries.into_iter().map(|e| (e.name, e.on)).collect()
        };
        assert!(found(&mut app, "order: by type").is_empty());
        app.table.columns.push(Column::Type);
        let by_type = |on| ("Order: By type".to_string(), on);
        assert_eq!(found(&mut app, "by type"), [by_type(false)]);
        let _ = app.update(Message::SortBy(Column::Type));
        assert_eq!(found(&mut app, "by type"), [by_type(true)]);
        let _ = app.update(Message::SortBy(Column::Type));
        let reversed = ("Order: By type, reversed".to_string(), true);
        assert_eq!(found(&mut app, "by type"), [by_type(false), reversed]);
        for most in ["newest", "largest", "a to z"] {
            assert_eq!(found(&mut app, most).len(), 1, "{most}");
        }
    }

    /// A sheet that nobody types in has one line for the orders, which opens their own, and leaves
    /// out what has a button beside it.
    #[test]
    fn a_touch_screen_s_actions_have_one_line_for_the_order() {
        let mut app = touch_window(Table::default(), PHONE, 1.0);
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        let entries = app.shown_entries();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_ref()).collect();
        assert_eq!(names[..2], ["Order\u{2026}", "Fields\u{2026}"]);
        assert_eq!(entries[0].note, "Newest");
        assert!(!names.contains(&"Filter\u{2026}") && !names.contains(&"Show preview"));
        let _ = app.update(Message::MenuRun(0));
        assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Order));
    }

    const PHONE: iced::Size = iced::Size::new(390.0, 800.0);
    const TABLET: iced::Size = iced::Size::new(1280.0, 800.0);

    /// What a phone's rows are ordered by shows in them, whatever it is: the menu offers what else
    /// shows there, as it does for a mouse.
    #[test]
    fn a_phone_s_order_menu_has_what_shows_in_its_rows() {
        let mut app = touch_window(Table::default(), PHONE, 1.0);
        let most = ["\u{2022} Newest", "Largest", "A to Z", "By folder"];
        let rest = ["[ ] Reverse | Oldest", "Fields\u{2026}"];
        assert_eq!(order_menu(&mut app), [&most[..], &rest].concat());
        app.table.columns = vec![
            Column::Name,
            Column::Type,
            Column::Owner,
            Column::Created,
            Column::Folder,
        ];
        app.order = Order::by(Column::Owner).reversed();
        assert_eq!(
            order_menu(&mut app),
            [
                "Newest",
                "Largest",
                "A to Z",
                "By type",
                "Newest created",
                "By folder",
                "\u{2022} By owner",
                "[x] Reverse | Z to A",
                "Fields\u{2026}"
            ]
        );
    }

    /// The Fields sheet: the Columns menu for rows that have none. The name is always there, and
    /// what stands at the right end, or finds no room under the name, says so.
    #[test]
    fn the_fields_sheet_lists_what_can_stand_under_the_name() {
        let mut app = touch_window(Table::default(), PHONE, 1.0);
        for from in [MenuKind::Order, MenuKind::Actions] {
            let _ = app.update(Message::OpenMenu(from));
            choose(&mut app, "Fields\u{2026}");
            let menu = app.menu.as_ref().unwrap();
            assert_eq!((menu.kind, menu.anchor), (MenuKind::Columns, None));
        }
        let new = [
            "[x] Folder",
            "[x] Size",
            "[x] Modified | On the right",
            "[ ] Type",
            "[ ] Extension",
            "[ ] Created",
            "[ ] Last opened",
            "[ ] Owner",
            "[ ] Marks",
            "\u{2022} Normal",
            "Large",
            "Reset fields (off)",
        ];
        assert_eq!(listed(&app), new);
        assert_eq!(app.menu.as_ref().unwrap().at, 0);
        // Ticked, each shows at once: the fourth in place of the third. The lines stay in place.
        for name in ["Type", "Owner"] {
            choose(&mut app, name);
        }
        let under = |app: &App| app.phone_fields().unwrap().0;
        assert_eq!(under(&app), [Column::Folder, Column::Size, Column::Owner]);
        let lines = listed(&app);
        assert_eq!(
            lines[..4],
            [
                "[x] Folder",
                "[x] Size",
                "[x] Modified | On the right",
                "[x] Type | Hidden, no room"
            ]
        );
        assert_eq!(lines.last().unwrap(), "Reset fields");
        // Another order, another field at the end; the date goes under the name for it.
        app.order = Order::LARGEST;
        assert!(listed(&app).contains(&"[x] Size | On the right".into()));
        assert_eq!(
            under(&app),
            [Column::Folder, Column::Modified, Column::Owner]
        );
        choose(&mut app, "Reset fields");
        assert_eq!(app.table, Table::default());
        // What the index lacks is behind one line, as with a mouse.
        app.set_kept(engine::AttrSet::EMPTY);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        assert_eq!(
            listed(&app)[..6],
            [
                "[x] Folder",
                "[x] Size | On the right",
                "[x] Modified",
                "[ ] Type",
                "[ ] Extension",
                "4 more need indexing"
            ]
        );
    }

    /// Without a drag: a field's own page moves it in the line under the name, a step at a time.
    #[test]
    fn a_field_s_page_moves_it_earlier_and_later() {
        let table = Table {
            columns: vec![
                Column::Name,
                Column::Folder,
                Column::Size,
                Column::Modified,
                Column::Type,
                Column::Owner,
            ],
            ..Table::default()
        };
        let mut app = touch_window(table, PHONE, 1.0);
        let under = |app: &App| app.phone_fields().unwrap().0;
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let _ = app.update(Message::MenuPage(Page::Title(Column::Size)));
        let page = [
            "\u{2039} Fields",
            "Largest first",
            "Smallest first",
            "Earlier",
            "Later",
        ];
        assert_eq!(listed(&app), page);
        choose(&mut app, "Earlier");
        assert_eq!(under(&app), [Column::Size, Column::Folder, Column::Type]);
        assert!(listed(&app).contains(&"Earlier (off)".into()));
        choose(&mut app, "Later");
        // Past the date, which stands at the right end: each step is seen.
        choose(&mut app, "Later");
        assert_eq!(under(&app), [Column::Folder, Column::Type, Column::Size]);
        assert!(listed(&app).contains(&"Later (off)".into()));
        choose(&mut app, "\u{2039} Fields");
        assert_eq!(lit(&app), "Size");
        // The one with no room comes in, and the last goes; it has no place after that.
        let _ = app.update(Message::MenuPage(Page::Title(Column::Owner)));
        assert!(listed(&app).contains(&"Later (off)".into()));
        choose(&mut app, "Earlier");
        assert_eq!(under(&app), [Column::Folder, Column::Type, Column::Owner]);
        // The one at the right end has its place from the order.
        let _ = app.update(Message::MenuBack);
        let _ = app.update(Message::MenuPage(Page::Title(Column::Modified)));
        let lines = listed(&app);
        assert_eq!(lines[1], "\u{2022} Newest first");
        assert_eq!(lines[3..], ["Earlier (off)", "Later (off)"]);
    }

    #[test]
    fn large_rows_keep_the_place_in_the_list_and_a_mouse_s_rows_their_height() {
        for (size, large) in [(PHONE, 88.0), (TABLET, 88.0)] {
            let dir = testkit::TempDir::new();
            let mut app = touch_window(Table::default(), size, 1.0);
            app.store_dir = Some(dir.to_path_buf());
            app.list.set_total(400);
            app.list.scroll = app.list.top(150);
            let _ = app.update(Message::OpenMenu(MenuKind::Columns));
            for (name, high) in [("Large", large), ("Normal", 64.0), ("Large", large)] {
                choose(&mut app, name);
                assert_eq!(app.list.touch_row, high);
                assert_eq!((app.table.row, app.list.row), (tokens::ROW, tokens::ROW));
                assert_eq!(app.list.scroll, app.list.top(150), "{name}");
                assert!(listed(&app).contains(&format!("\u{2022} {name}")));
            }
            assert!(crate::wait_for_running(Duration::from_secs(10)));
            let file = std::fs::read_to_string(dir.join("prefs.tsv")).unwrap();
            assert!(file.contains("table_touch_row\tlarge\n"), "{file}");
            assert!(!file.contains("table_row\t"), "{file}");
            // The other window, or the next start, has it too.
            let again = store::Prefs::load(Some(&dir)).table;
            let mut other = touch_window(Table::default(), size, 1.0);
            other.set_table(again);
            assert_eq!(other.list.touch_row, large);
            // A window turned on its side with the keyboard up has rows of one line, and has
            // them back after.
            let _ = other.update(Message::Resized(iced::Size::new(840.0, 135.0)));
            assert_eq!(other.list.touch_row, view::short_row());
            let _ = other.update(Message::Resized(size));
            assert_eq!(other.list.touch_row, large);
        }
        // Text twice as large has rows to hold it, and as much more for the picture.
        let mut app = touch_window(Table::default(), PHONE, 2.0);
        let normal = app.list.touch_row;
        let _ = app.update(Message::Table(Change::Large(true)));
        assert_eq!(app.list.touch_row, normal + tokens::TOUCH_ROW_MORE);
    }

    /// A tablet has the table, and so its menus, but for what only a mouse does; they open under
    /// the header, and its order as a sheet, as a phone's.
    #[test]
    fn a_tablet_s_columns_menu_has_the_touch_rows_heights() {
        let mut app = touch_window(Table::default(), TABLET, 1.0);
        let _ = app.update(Message::OpenMenu(MenuKind::Order));
        assert_eq!(app.menu.as_ref().unwrap().anchor, None);
        choose(&mut app, "Columns\u{2026}");
        let at = app.menu.as_ref().unwrap().anchor.unwrap();
        assert_eq!(
            (at.x, at.y),
            (view::columns_menu(&app), view::results_top(&app))
        );
        let lines = listed(&app);
        assert_eq!(lines[..3], ["Name", "[x] Folder", "[x] Size"]);
        assert_eq!(
            lines[lines.len() - 4..],
            [
                "\u{2022} Normal",
                "Large",
                "[x] Header row",
                "Reset table (off)"
            ]
        );
        let _ = app.update(Message::MenuPage(Page::Title(Column::Folder)));
        for name in ["Fit to contents", "Wider", "Move right", "Hide column"] {
            assert!(listed(&app).iter().any(|l| l.starts_with(name)), "{name}");
        }
        choose(&mut app, "Wider");
        choose(&mut app, "Move right");
        assert_eq!(app.table.columns[1], Column::Size);
    }

    #[test]
    fn an_entry_s_menu_lists_each_action_with_its_keys() {
        let mut app = app();
        let _ = app.update(page(&app, 0, rows(3), false));
        let entries = app.menu_entries(MenuKind::Item);
        let keys = |name: &str| entries.iter().find(|e| e.name == name).map(|e| e.keys);
        assert_eq!(keys("Open"), Some("Enter"));
        assert_eq!(keys("Show in folder"), Some("Ctrl Enter"));
        assert_eq!(keys("Copy path"), Some("Ctrl C"));
        assert_eq!(keys("Copy name"), Some("Ctrl Shift C"));
        // The file manager's deeds this system has, each with its picture; a folder has no
        // Open with (it opens in the file manager).
        let d = system::deeds();
        let has = |name: &str| entries.iter().any(|e| e.name == name && e.glyph.is_some());
        assert_eq!(has("Open with\u{2026}"), d.open_with);
        assert_eq!(has("Share\u{2026}"), d.share);
        assert_eq!(has("Properties"), d.properties);
        assert_eq!(has("Copy"), d.copy_file);
        assert_eq!(has("Open terminal in its folder"), d.terminal);
        assert_eq!(has(&format!("Move to the {}", system::TRASH)), d.trash);
        assert_eq!(has("More options"), d.more_options);
        // A right-click selects the row and opens the menu.
        let _ = app.update(Message::RowMenu(2));
        assert_eq!(app.list.selected, 2);
        assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Item));
    }

    #[test]
    fn a_right_click_opens_the_menu_at_the_pointer_with_only_the_entrys_actions() {
        let mut app = app();
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::RightPress(iced::Point::new(120.0, 200.0)));
        let _ = app.update(Message::RowMenu(1));
        let m = app.menu.clone().expect("open");
        assert_eq!(m.anchor, Some(Anchor { x: 120.0, y: 200.0 }));
        assert!(app.pointer.is_none(), "the point is used once");
        let shown = app.shown_entries();
        assert_eq!(shown[0].name, "Open");
        assert!(
            shown.iter().all(|e| e.glyph.is_some()),
            "each has its picture"
        );
        assert!(
            !shown
                .iter()
                .any(|e| matches!(e.group, Group::View | Group::Settings)),
            "the window's switches are in Ctrl+K's"
        );
        // The keyboard moves through it and runs an entry as in the Ctrl+K menu.
        let _ = app.update(Message::Key(Press::Down));
        assert_eq!(app.menu.as_ref().map(|m| m.at), Some(1));
    }

    /// What concerns an entry is in its menu, what the window does in Ctrl+K's, and nothing in
    /// both. A key goes from one to the other.
    #[test]
    fn the_entry_s_menu_and_the_window_s_share_nothing() {
        let mut app = app();
        app.summon = true;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(3), false));
        let names = |app: &App| -> Vec<String> {
            app.shown_entries().into_iter().map(|e| e.name).collect()
        };
        let kind = |app: &App| app.menu.as_ref().map(|m| (m.kind, m.anchor));
        let _ = app.update(Message::RightPress(iced::Point::new(120.0, 200.0)));
        let _ = app.update(Message::RowMenu(1));
        let of_entry = names(&app);
        let _ = app.update(Message::Key(Press::CtrlK));
        assert_eq!(kind(&app), Some((MenuKind::Actions, None)));
        let of_window = names(&app);
        assert!(of_window.iter().any(|n| n == "Open full Dizzy Spell"));
        assert!(of_window.iter().any(|n| n == "Dark theme"));
        for name in &of_entry {
            assert!(!of_window.contains(name), "{name} is in both");
        }
        let _ = app.update(Message::Key(Press::Menu));
        assert_eq!(kind(&app), Some((MenuKind::Item, None)));
        assert_eq!(names(&app), of_entry);
        let _ = app.update(Message::Key(Press::Menu));
        assert!(app.menu.is_none());
        // With nothing selected there is nothing to have a menu.
        let _ = app.update(page(&app, 0, Vec::new(), false));
        let _ = app.update(Message::Key(Press::Menu));
        assert!(app.menu.is_none());
        let _ = app.update(Message::Key(Press::CtrlK));
        assert_eq!(names(&app), of_window);
    }

    /// A picture of the window with a right-click's menu open near its bottom right, for a
    /// look. Run: `SHOT=/tmp/menu.ppm cargo test -p dizzy-ui --lib -- --ignored
    /// context_menu_shot` (`SHOT_DARK=1` for the dark theme, `SHOT_AT=x,y` for the point,
    /// `SHOT_TOUCH=1` for the touch layout).
    #[test]
    #[ignore]
    fn context_menu_shot() {
        // SHOT_TOUCH: the phone's layout, a long press's menu.
        system::set_touch_for_test(std::env::var("SHOT_TOUCH").is_ok());
        let mut app = app();
        app.width = 1000.0;
        app.height = 640.0;
        if std::env::var("SHOT_DARK").is_ok() {
            app.tokens = tokens::DARK;
        }
        let names = [
            "/home/ada/Documents/Quarterly report.pdf",
            "/home/ada/Pictures/2024/beach.jpg",
            "/home/ada/Music",
            "/home/ada/src/dizzy-spell/Cargo.toml",
            "/home/ada/Downloads/setup.exe",
        ];
        let _ = app.update(page(&app, 0, names.iter().map(|n| row(n)).collect(), false));
        let (x, y) = std::env::var("SHOT_AT")
            .ok()
            .and_then(|s| {
                let (x, y) = s.split_once(',')?;
                Some((x.parse().ok()?, y.parse().ok()?))
            })
            .unwrap_or((420.0, 150.0));
        let _ = app.update(Message::RightPress(iced::Point::new(x, y)));
        let _ = app.update(Message::RowMenu(1));
        let _ = app.update(Message::Key(Press::Down));
        crate::view::testing::shot(&mut app, 1000.0, 640.0, "/tmp/context-menu.ppm");
    }

    #[test]
    fn the_menu_opens_before_the_history_is_read_and_takes_it_in_after() {
        let mut app = app();
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::OpenMenu(MenuKind::Item));
        // Open at once, with the history's entries as for an entry with none, Forget too.
        assert!(app.menu.is_some() && app.menu_usage.is_none());
        let names = |app: &App| -> Vec<String> {
            app.shown_entries().into_iter().map(|e| e.name).collect()
        };
        assert!(names(&app).iter().any(|n| n == "Pin to the first view"));
        let before = names(&app).len();
        let path = app.usage_target().unwrap();
        let used = |p: &Path| {
            Some(Box::new(UsedItem {
                path: p.to_path_buf(),
                uses: 3,
                last_used: Some(0),
                short: 1.0,
                long: 1.0,
                home: true,
                lowered: false,
                pins: Vec::new(),
            }))
        };
        // A late answer about another entry is dropped.
        let _ = app.update(Message::MenuUsage(PathBuf::from("/elsewhere"), used(&path)));
        assert!(app.menu_usage.is_none());
        let _ = app.update(Message::MenuUsage(path.clone(), used(&path)));
        assert!(names(&app).iter().any(|n| n == "Unpin from the first view"));
        assert_eq!(names(&app).len(), before, "the menu keeps its height");
        // Once the menu is closed, a late answer changes nothing.
        let _ = app.update(Message::CloseMenu);
        app.menu_usage = None;
        let _ = app.update(Message::MenuUsage(path.clone(), used(&path)));
        assert!(app.menu_usage.is_none());
    }

    #[test]
    fn keys_the_actions_menu_lists_work_while_it_is_open() {
        let mut app = app();
        app.width = 1000.0;
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        let _ = app.update(Message::Key(Press::CtrlI));
        assert!(app.menu.is_none());
        assert!(app.preview_on());
        // Closing alone gives one task (focus back to the query); an action adds its own.
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        let closing = app.update(Message::Key(Press::Esc)).units();
        for key in [
            Press::CtrlEnter,
            Press::CtrlShiftEnter,
            Press::CtrlC,
            Press::CtrlShiftC,
        ] {
            let _ = app.update(Message::OpenMenu(MenuKind::Actions));
            let task = app.update(Message::Key(key));
            assert!(app.menu.is_none(), "{key:?}");
            assert!(task.units() > closing, "{key:?} only closed the menu");
        }
    }

    #[test]
    fn only_apps_and_only_on_windows_offer_to_run_as_administrator() {
        let mut app = app();
        let calc = format!("{}Calc!App", engine::apps::SHELL_APPS);
        for (path, runs) in [
            ("/r/setup.EXE", true),
            ("/r/Editor.lnk", true),
            (calc.as_str(), true),
            ("/r/setup.txt", false),
            ("/r/exe", false),
        ] {
            app.list.put(0, vec![Item::new(row(path), &[])], 1);
            let _ = app.update(Message::OpenMenu(MenuKind::Actions));
            let entries = app.shown_entries();
            let offered = entries.iter().any(|e| e.name == "Run as administrator");
            assert_eq!(offered, runs && cfg!(windows), "{path}");
            assert_eq!(system::elevates(Path::new(path)), runs, "{path}");
            app.menu = None;
        }
    }

    #[test]
    fn enter_runs_an_entry_after_the_menu_shrank_under_the_highlight() {
        let mut app = app();
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::OpenMenu(MenuKind::Actions));
        let _ = app.update(Message::Key(Press::PageDown));
        assert_eq!(
            app.shown_entries()[app.menu.as_ref().unwrap().at].name,
            "Open settings"
        );
        // The results empty while the menu is open: the row actions leave it.
        let _ = app.update(Message::EngineChanged);
        let _ = app.update(page(&app, 0, Vec::new(), false));
        assert_eq!(app.shown_entries().last().unwrap().name, "Open settings");
        let _ = app.update(Message::Key(Press::Enter));
        assert!(app.menu.is_none());
        assert!(app.settings_open);
    }

    #[test]
    fn the_actions_menu_over_settings_has_no_row_actions() {
        let mut app = app();
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::Key(Press::CtrlComma));
        let _ = app.update(Message::Key(Press::CtrlK));
        assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Actions));
        let names: Vec<String> = app.shown_entries().into_iter().map(|e| e.name).collect();
        assert!(
            !names.iter().any(|n| n == "Open" || n == "Copy path"),
            "{names:?}"
        );
    }

    #[test]
    fn the_filters_the_order_and_the_status_are_reached_with_the_keyboard() {
        let mut app = app();
        let open = |app: &App| app.menu.as_ref().map(|m| m.kind);
        let _ = app.update(Message::Key(Press::CtrlF));
        assert_eq!(open(&app), Some(MenuKind::Filter));
        let _ = app.update(Message::Key(Press::CtrlF));
        assert_eq!(open(&app), None);
        for (typed, then) in [
            ("filter", Some(MenuKind::Filter)),
            ("index status", Some(MenuKind::Status)),
            ("largest", None),
        ] {
            app.menu = None;
            let _ = app.update(Message::Key(Press::CtrlK));
            assert_eq!(app.menu.as_ref().unwrap().at, 0, "on the first action");
            let _ = app.update(Message::MenuQuery(typed.into()));
            let _ = app.update(Message::Key(Press::Enter));
            assert_eq!(open(&app), then, "{typed}");
        }
        assert_eq!(app.order, Order::LARGEST);
    }

    #[test]
    fn a_page_of_the_filter_menu_starts_on_the_choice_in_use() {
        let mut app = app();
        let _ = app.update(Message::AddFilter(Filter::parse("size:>1gb").unwrap()));
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        let entries = app.shown_entries();
        assert!(entries.iter().all(|e| !matches!(e.msg, Message::Noop)));
        for (page, name) in [(Kind::Size, "Over 1 GB"), (Kind::Type, "Any type")] {
            let _ = app.update(Message::MenuPage(Page::Filter(page)));
            let at = app.menu.as_ref().unwrap().at;
            assert_eq!(app.shown_entries()[at].name, name);
        }
        // With no folder, choosing one starts its word in the query.
        let _ = app.update(Message::MenuBack);
        let folder = |app: &App| {
            let mut all = app.shown_entries().into_iter();
            all.position(|e| e.name == "In folder").unwrap()
        };
        app.line.text = "tax".into();
        let _ = app.update(Message::MenuRun(folder(&app)));
        assert_eq!(app.line.text, "tax in:");
    }

    #[test]
    fn going_back_in_the_filter_menu_keeps_its_field_focused() {
        let mut app = app();
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        let _ = app.update(Message::MenuPage(Page::Filter(Kind::Size)));
        // Esc took focus from the field (iced's text input drops it); going back returns it.
        assert_eq!(app.update(Message::Key(Press::Esc)).units(), 1);
        assert!(app.menu.as_ref().is_some_and(|m| m.page.is_none()));
        let _ = app.update(Message::MenuPage(Page::Filter(Kind::Size)));
        // A click on "‹ All filters" does too.
        assert_eq!(app.shown_entries()[0].name, "‹ All filters");
        assert!(app.update(Message::MenuRun(0)).units() >= 1);
        assert!(app.menu.as_ref().is_some_and(|m| m.page.is_none()));
    }
}
