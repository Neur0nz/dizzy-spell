//! Running a search: the query made of the words and the filters, its reading on the other
//! layout, and when a search runs again.

use crate::*;
use appcore::search::top_rows;

impl App {
    /// The type the type token selects.
    pub fn file_type(&self) -> Option<FileType> {
        self.line.filters.iter().find_map(Filter::as_type)
    }

    /// A filter word typed in the query (`dm:7d `) becomes the same token the Filter menu
    /// makes, once something follows it.
    pub(crate) fn absorb_filters(&mut self) {
        // The words after `ps:` are of programs, those after `settings:` of pages.
        if self.no_search() || self.asks_programs().is_some() || self.asks_pages().is_some() {
            return;
        }
        let pair = self.keyboards.filter_pair.clone();
        filters::latin_words(&mut self.line.text, pair.as_deref());
        let before: Vec<Kind> = self.line.filters.iter().map(|f| f.kind).collect();
        filters::absorb(&mut self.line.text, &mut self.line.filters);
        self.settle_new_token(&before);
    }

    /// A token that was not in the query line before settles in.
    pub(crate) fn settle_new_token(&mut self, before: &[Kind]) {
        if let Some(kind) = self
            .line
            .filters
            .iter()
            .map(|f| f.kind)
            .find(|k| !before.contains(k))
        {
            let now = self.tick();
            self.motion.token.0 = Some(kind);
            self.motion.token.1.restart(false, now);
        }
    }

    /// Read words in the keyboard layouts `other` reads them in.
    pub(crate) fn pair_as(&mut self, other: &App) {
        let (ours, theirs) = (&mut self.keyboards, &other.keyboards);
        if ours.two_layouts != theirs.two_layouts || ours.layout_ids != theirs.layout_ids {
            ours.two_layouts = theirs.two_layouts;
            ours.layout_ids.clone_from(&theirs.layout_ids);
            ours.layouts.clone_from(&theirs.layouts);
            self.set_pairs();
        }
    }

    /// Choose the layout pairs again (`Keyboards::set_pairs`): whether the search's changed.
    pub(crate) fn set_pairs(&mut self) -> bool {
        self.keyboards.set_pairs()
    }

    /// The layout that `PickLayout` of a layout not in the pair would push out.
    pub fn layout_replaced_next(&self) -> Option<String> {
        self.keyboards.replaced_next()
    }

    /// The typed reading found nothing, and the other reading fills the list in its place.
    pub fn typed_found_nothing(&self) -> bool {
        self.readings.typed_found_nothing()
    }

    /// The headings while the reading not in the list shows above it (`Readings::heads`);
    /// none on the first view.
    pub fn reading_heads(&self) -> Option<[(String, String); 2]> {
        if self.home() {
            return None;
        }
        self.readings.heads(&self.line.text)
    }

    /// What the history keeps as typed when an entry is used: the words of the reading that
    /// filled the list, then the filters, so that a past search brings its filters back. The
    /// history's ranking reads only the words.
    pub(crate) fn typed_for_history(&self, words: Vec<String>) -> String {
        let mut v = words;
        if !v.is_empty() {
            v.extend(self.line.filters.iter().map(|f| f.word.clone()));
        }
        v.join(" ")
    }

    /// The words to highlight in the rows of the list: the reading that fills it.
    pub(crate) fn list_words(&self) -> Vec<String> {
        self.readings.list_words(&self.line.text)
    }

    /// When the found counts are in and Tab has not chosen, the list shows the typed reading
    /// unless it found nothing and the other found something (`Readings::settle`).
    pub(crate) fn settle_reading(&mut self) -> Task<Message> {
        if self.readings.settle() {
            self.search()
        } else {
            Task::none()
        }
    }

    /// Run a new query, from its first row. Rows and counts arrive as messages, never on this
    /// thread.
    pub(crate) fn search(&mut self) -> Task<Message> {
        if self.space.is_some() {
            return self.weigh();
        }
        // (Before anything else is shown: no answer or command stays of the text before.)
        self.work_out();
        if let Some(list) = self.list_programs() {
            self.unstand();
            return list;
        }
        let hold = self.await_rows();
        self.procs = None;
        if let Some(past) = self.waiting.take() {
            past.end(false);
        }
        // A new search shows its list; a tap or Ctrl+I shows an entry's page again.
        self.page = false;
        self.back = None;
        self.list.restart(true);
        self.top_fresh = true;
        self.top_window = None;
        self.moved = false;
        let run = self.run();
        Task::batch([hold, run, self.load_home_item()])
    }

    /// Whether the window is minimized, where the system says so (`away`).
    pub fn is_away(&self) -> bool {
        self.away
    }

    /// Whether results show nowhere: the window is minimized, or shows the running programs,
    /// Settings or the first view (but for its filter menu, which counts the files of each type).
    pub(crate) fn unseen(&self) -> bool {
        let counting = |m: &Menu| m.kind == MenuKind::Filter;
        self.away
            || self.procs.is_some()
            || ((self.home() || self.settings_open) && !self.menu.as_ref().is_some_and(counting))
    }

    /// The index changed while nothing shows results: they are run again once something does.
    /// Until then the last run is let go, whose index would stay in memory beside the new one,
    /// and what it still brings is dropped.
    pub(crate) fn fall_behind(&mut self) -> Task<Message> {
        if self.home() && !self.away {
            return self.rest_at_home();
        }
        self.behind = true;
        self.let_go();
        Task::none()
    }

    /// The index changed while this window waits hidden for its next summon: let go of the last
    /// run, whose index would stay in memory beside the new one, and of what it still brings.
    /// Nothing is read again; the window catches up as it shows.
    pub(crate) fn let_go(&mut self) {
        self.let_known_go();
        if self.stop_run() {
            self.waiting = None;
            self.next_seq();
        }
    }

    /// The first view shows, not results: nothing of a search is kept, and none runs until
    /// something shows it (`catch_up`). It would read and count every entry for nobody, at
    /// each start and each time the query is cleared.
    fn rest_at_home(&mut self) -> Task<Message> {
        self.rest();
        // The Columns menu opens here too, and no run says what the index has.
        self.set_kept(self.engine.attrs());
        self.suggest().collect().map(Message::Together)
    }

    /// Something else than results shows: nothing of a search is kept.
    pub(crate) fn rest(&mut self) {
        self.behind = true;
        self.unsearch();
        self.list.forget();
    }

    /// Let go of the run and of what it brought, but for the rows, which show until others come.
    pub(crate) fn unsearch(&mut self) {
        self.let_known_go();
        self.stop_run();
        self.run = Run::default();
        self.next_seq();
        self.waiting = None;
        self.owes_frame |= self.counts.take().is_some();
        self.top.clear();
        self.set_top_at(None);
        self.readings = Readings::default();
    }

    /// Whether `m`, what is read again after a change to the index, is what shows already: what
    /// the first view shows (`fall_behind`), or the group of files (`follow_known`). Then
    /// nothing is drawn for it, unless a frame is owed for what changed before it.
    pub(crate) fn is_old_news(&self, m: &Message) -> bool {
        let all = match m {
            Message::Together(all) => all,
            Message::Known { look, found, .. } => return self.shows_known(*look, found.as_ref()),
            Message::FollowKnown(_) | Message::Noop => return true,
            _ => return false,
        };
        !self.owes_frame
            && self.home()
            && !self.settings_open
            && all.iter().all(|m| match m {
                Message::Suggested(items) => *items == self.first.suggested,
                Message::Past(past) => *past == self.line.past,
                _ => false,
            })
    }

    /// Stop what the run has under way, for a search typed past or not shown (the tiny
    /// profile reads from disk), and let go of its handles. Whether it had any.
    fn stop_run(&mut self) -> bool {
        let old = [self.run.handle.take(), self.run.side.take()];
        if old.iter().all(Option::is_none) {
            return false;
        }
        old.iter().flatten().for_each(|h| h.cancel());
        let_go(old);
        true
    }

    /// Number the next run: what an older one still brings is dropped.
    fn next_seq(&mut self) {
        self.seq += 1;
        self.live.store(self.seq, Ordering::Relaxed);
    }

    /// Read again what a change to the index left (`fall_behind`), if it shows again.
    pub fn catch_up(&mut self) -> Task<Message> {
        if self.away {
            return Task::none();
        }
        let mut tasks = vec![self.programs_again()];
        if std::mem::take(&mut self.missed) {
            if self.settings_open {
                self.settings.report = self.engine.walk_report();
                tasks.push(self.read_index_use());
            }
            if self.home() {
                self.set_kept(self.engine.attrs());
                tasks.push(self.suggest());
            }
        }
        if self.behind && !self.unseen() {
            self.behind = false;
            tasks.push(self.rerun_quietly());
        }
        Task::batch(tasks)
    }

    /// Run the query again over a changed index or history, keeping the selection by identity
    /// and the view where it is.
    ///
    /// Not a search inside files: it reads the index as it was when it began, and running it
    /// again would read its files again and lose its place, its rows coming only as they are
    /// read; while indexing, changes come several times a second, and it would never end. A
    /// new search sees the changes. The one exception is a search begun before the index was
    /// complete: it runs again once it is, from its first row.
    pub(crate) fn rerun(&mut self) -> Task<Message> {
        self.rerun_as(false)
    }

    /// `rerun` for a change to the index: what it brings comes as one message, for one view and
    /// one frame (rather than the rows, the top hits and the counts each on their own). The
    /// list shows the last run's rows meanwhile, so nothing waits on screen for the slowest
    /// part; but for a search whose own first rows have not come, which someone does wait for.
    pub(crate) fn rerun_quietly(&mut self) -> Task<Message> {
        self.rerun_as(!self.waiting())
    }

    fn rerun_as(&mut self, quiet: bool) -> Task<Message> {
        if self.space.is_some() || self.procs.is_some() {
            return Task::none();
        }
        if self.run.reading.is_some() {
            if !self.run.inside_early || status::index_partial(&self.status) {
                return Task::none();
            }
            self.list.restart(true);
            return self.run();
        }
        let (a, b) = self.list.shown();
        let selected = (!self.home()).then(|| self.list.selected_item()).flatten();
        // The group of files keeps a selection of its own.
        let selected = selected.filter(|_| self.list.inside_at(self.list.selected).is_none());
        // The list follows a row the person chose. At the top, with none chosen, what stands over
        // the rows stays in view, whatever comes in under it; and with the selection on a top hit,
        // the list's own is nothing they see.
        let top = self.list.scroll == 0.0 && self.list.above_shows();
        let follow = self.top_at.is_none() && !self.on_lead() && (self.moved || !top);
        self.list.keep = selected.map(|i| list::Keep {
            path: i.row.path.clone(),
            index: self.list.selected,
            shown: follow && (a..b).contains(&self.list.selected),
        });
        self.list.restart(false);
        if !quiet {
            return self.run();
        }
        let run = self.run_as(true).collect().map(Message::Together);
        self.rerun_began = Some(Instant::now());
        // The names do not wait for the files of the chosen folders, which are listed anew.
        let known = self.group.apart.take();
        Task::batch([run, known.unwrap_or_else(Task::none)])
    }

    /// Whether a search inside files is at work: reading files, or, held at its guard, still
    /// listing the files it would read (the question it asks gives their number and size).
    pub fn reading_files(&self) -> bool {
        self.run
            .reading
            .is_some_and(|p| !p.done && !(p.held && p.listed))
    }

    /// Whether the search inside files has read for long enough to say how far it is, and to be
    /// stopped. Most are done before a person could read either: shown at once, they would come
    /// and go with every key typed.
    pub(crate) fn reads_on(&self) -> bool {
        self.run.reads_long && self.run.reading.is_some_and(|p| !p.done && !p.held)
    }

    /// How far the search inside files got, as the bottom bar says it: until this one is done or
    /// takes long, what the one before it said.
    pub(crate) fn reading_said(&self) -> Option<engine::ContentProgress> {
        let now = self.run.reading?;
        let said = now.done || now.held || now.unavailable || self.run.reads_long;
        if said {
            Some(now)
        } else {
            self.run.read_before
        }
    }

    /// Whether the first rows of the current run are being read.
    pub fn waiting(&self) -> bool {
        if let Some(w) = &self.space {
            return w.waiting();
        }
        let runs = self.run.handle.is_some() || self.asks_pages().is_some();
        runs && self.rows_seq != self.seq && self.list.fetching.is_some()
    }

    fn run(&mut self) -> Task<Message> {
        self.run_as(false)
    }

    /// Run the query; `quiet` for a re-run whose messages are gathered into one by the caller
    /// (`rerun_quietly`), the counts and other aside results included; but for the files known to
    /// hold the words (`Group::apart`).
    fn run_as(&mut self, quiet: bool) -> Task<Message> {
        self.rerun_began = None;
        if self.home() && self.unseen() {
            return self.rest_at_home();
        }
        if self.asks_pages().is_some() {
            return self.list_pages();
        }
        if self.no_search() {
            let _ = self.rest_at_home();
            self.behind = false;
            self.look_inside = None;
            self.list.set_offer(false);
            return self.load_preview();
        }
        self.behind = false;
        self.stop_run();
        self.run = Run {
            read_before: self.reading_said(),
            ..Run::default()
        };
        self.next_seq();
        let seq = self.seq;
        match self.line.query() {
            Err(e) => {
                self.run.error = Some(e);
                self.let_known_go();
                self.waiting = None;
                self.look_inside = None;
                self.list.set_offer(false);
                self.list.expect_quotes(false);
                self.list.growing = false;
                self.top.clear();
                self.set_top_at(None);
                // Nothing runs, so neither reading has anything to say.
                self.readings = Readings::default();
                self.load_preview()
            }
            Ok(q) => {
                self.readings.main_count = None;
                // A search inside files reads files: not twice, for a reading it may not mean.
                let reading = self.keyboards.pair.as_ref().and_then(|p| {
                    let r = p.other_reading(&q).filter(|_| q.content.is_empty())?;
                    Some((r, p.clone()))
                });
                let Some((reading, pair)) = reading else {
                    self.readings.other = None;
                    self.readings.swapped = false;
                    return self.run_main(q, seq, None, quiet);
                };
                let [a, b] = pair.layouts();
                let (to, from) = if reading.layout == 0 { (a, b) } else { (b, a) };
                let (tag, typed_tag, name) =
                    (to.short.clone(), from.short.clone(), to.name.clone());
                let other = Other {
                    text: reading.words.join(" "),
                    reading,
                    typed_tag,
                    tag,
                    name,
                    items: Vec::new(),
                    count: None,
                    came: false,
                    swapped: self.readings.swapped,
                };
                // Until this reading's rows come, the last reading's stay up.
                let other = match self.readings.other.take() {
                    Some(last) if last.swapped == self.readings.swapped => Other {
                        items: last.items,
                        count: last.count,
                        ..other
                    },
                    _ => other,
                };
                let (main, side, side_words) = if self.readings.swapped {
                    (other.reading.query.clone(), q, data::words(&self.line.text))
                } else {
                    (q, other.reading.query.clone(), other.reading.words.clone())
                };
                self.readings.other = Some(other);
                self.run_main(main, seq, Some((side, side_words)), quiet)
            }
        }
    }

    /// The top hits of the run filling the list, off this thread; with no words, what the
    /// first view suggests instead.
    fn rank(&mut self, h: Arc<Handle>) -> Task<Message> {
        let seq = self.seq;
        let engine = self.engine.clone();
        let words = self.list_words();
        let (order, pages) = (self.order, self.names_pages());
        let all_apps = h.query().file_type == Some(FileType::Apps);
        if all_apps && words.is_empty() {
            return self.job(
                move || top_rows(&engine, &h, &words, order, pages),
                move |hits| Message::TopHits { seq, hits },
            );
        }
        if data::words(&self.line.text).is_empty() {
            self.top.clear();
            self.set_top_at(None);
            return self.suggest();
        }
        self.job(
            move || top_rows(&engine, &h, &words, order, pages),
            move |hits| Message::TopHits { seq, hits },
        )
    }

    /// What the first view suggests, off this thread: used entries, and the past searches the
    /// query line offers. The disk space window has no first view.
    pub fn suggest(&self) -> Task<Message> {
        let engine = self.engine.clone();
        // It cannot weigh what a search inside files finds.
        let weighs = self.space.is_some();
        let past = blocking(
            move || {
                let mut past = engine.past_searches(PAST);
                let inside = |p: &String| {
                    engine::parse(p, 0).is_ok_and(|q| q.inside || !q.content.is_empty())
                };
                past.retain(|p| !weighs || !inside(p));
                past
            },
            Message::Past,
        );
        if weighs {
            return past;
        }
        let engine = self.engine.clone();
        let suggested = blocking(
            move || {
                appcore::home::used(&engine)
                    .into_iter()
                    .map(|(t, latest)| Opened {
                        // The last opened are in the order of these.
                        at: if latest {
                            t.why.opened
                        } else {
                            t.why.last_used
                        }
                        .unwrap_or(0),
                        latest,
                        is_dir: t.row.is_dir,
                        path: t.row.path,
                    })
                    .collect()
            },
            Message::Suggested,
        );
        Task::batch([suggested, past])
    }

    /// A result of the current run made off this thread: taken into the run's results when they
    /// are being gathered (`run_main`), else a task of its own, dropped once a newer run began.
    pub(crate) fn job<T: Send + 'static>(
        &mut self,
        f: impl FnOnce() -> T + Send + 'static,
        to: impl FnOnce(T) -> Message + Send + 'static,
    ) -> Task<Message> {
        let job = worker(f, to);
        match &mut self.run.gathering {
            Some(jobs) => {
                jobs.push(job);
                Task::none()
            }
            None => current(&self.live, self.seq, Task::perform(job, |m| m)),
        }
    }

    /// Run `q` for the list, and `side` (the other reading, with its words) for the short
    /// block above it, side by side off this thread.
    fn run_main(
        &mut self,
        q: Query,
        seq: u64,
        side: Option<(Query, Vec<String>)>,
        quiet: bool,
    ) -> Task<Message> {
        // The list's own run alone merges copies: what else reads matches reads every one.
        let run = |app: &App| {
            let h = app.engine.search_query(q.clone(), app.order.sort());
            h.merging(app.merge_copies)
        };
        let mut h = run(self);
        self.set_kept(h.attrs());
        if h.refused().is_some() && !self.kept.contains(self.order.sort().by.needs()) {
            // Ordered by what the index no longer keeps, there would be no results at all.
            self.order = Order::NEWEST;
            h = run(self);
        }
        // The shell runs a search too, not only a message of this window's.
        self.fit_list();
        let h = Arc::new(h);
        // Nobody waits for a quiet re-run or for the one behind the first view. A re-run while
        // rows are waited for is part of that wait.
        if !quiet && !self.home() && self.waiting.is_none() {
            self.waiting = slow::Search::begin(&q, &self.order.sort(), &self.status);
        }
        let to_read = self.offer_inside(&q);
        let known = self.look_known(&q, quiet);
        self.run.refused = h.refused().map(|r| r.to_string());
        self.run.handle = Some(h.clone());
        // A search inside files: its rows come as its files are read, each with a line of
        // text under it, in the list's order (no top hits).
        self.run.reading = h.content_progress();
        let inside = self.run.reading.is_some();
        self.list.expect_quotes(inside);
        self.list.growing = inside;
        self.run.inside_early = inside && status::index_partial(&self.status);
        if inside && self.consented.as_ref() == Some(h.query()) {
            h.consent();
        }
        // The top hits and the rows are gathered with the counts and the rest (`job`).
        self.run.gathering = Some(Vec::new());
        let ranked = if inside {
            self.top.clear();
            self.set_top_at(None);
            Task::none()
        } else {
            self.rank(h.clone())
        };
        let top = self.run.gathering.replace(Vec::new());
        // Dropped once a newer run has begun, as the rest is (the first view's suggestions
        // carry no run and always come).
        let fetch = self.fetch();
        let fetch = current(&self.live, seq, fetch);
        let rows = self.run.gathering.take();
        let similar = {
            let (engine, h, words) = (self.engine.clone(), h.clone(), self.list_words());
            worker(
                move || {
                    engine
                        .similar(&h, engine::SIMILAR_ROWS)
                        .into_iter()
                        .map(|s| Item::similar(s.row, &words))
                        .collect()
                },
                move |items| Message::Similar { seq, items },
            )
        };
        let small = h.is_small();
        let mut aside = vec![similar];
        if h.bounds_count() {
            let h = h.clone();
            aside.push(worker(
                move || h.quick_count(),
                move |count| Message::QuickCount { seq, count },
            ));
        }
        aside.push(worker(
            move || h.type_counts(),
            move |counts| Message::Counts { seq, counts },
        ));
        match quiet {
            true => {
                let known = known.map(|k| Task::perform(k, |m| m));
                self.group.apart = known.or(self.group.apart.take());
            }
            false => aside.extend(known),
        }
        if let Some(q) = to_read {
            let engine = self.engine.clone();
            aside.push(worker(
                move || engine.files_to_read(&q),
                move |files| Message::Inside { seq, files },
            ));
        }
        if let Some((q, words)) = side {
            // Not merged: its few rows tell whether the other reading finds anything, and
            // merging would read every match of a reading the person may not mean.
            let h = Arc::new(self.engine.search_query(q, self.order.sort()));
            self.run.side = Some(h.clone());
            aside.push(worker(
                move || {
                    let items: Vec<Item> = h
                        .rows(0, OTHER_ROWS)
                        .into_iter()
                        .map(|row| Item::new(row, &words))
                        .collect();
                    let count = match items.len() {
                        n if n < OTHER_ROWS => n as u64,
                        _ => h.count(),
                    };
                    (items, count)
                },
                move |(items, count)| Message::Side { seq, items, count },
            ));
        }
        let mut results = Results {
            rows: rows.unwrap_or_default(),
            top: top.unwrap_or_default(),
            aside,
        };
        if small {
            // The rest is in almost as soon as the rows: a key costs one view and one frame,
            // not two of each.
            results.aside.append(&mut results.rows);
            results.aside.append(&mut results.top);
        }
        Task::batch([
            fetch,
            ranked,
            gather(results, self.live.clone(), seq, self.took.clone()),
        ])
    }

    /// Offer to look for the words of `q` inside files, if that is a search of its own.
    /// Returns it, without the words, when the files it would read are to be counted.
    fn offer_inside(&mut self, q: &Query) -> Option<Query> {
        let last = self.look_inside.take();
        let inside = q.inside_files().filter(|_| self.engine.reads_files());
        let Some((mut of, text)) = inside.zip(self.text_of(q)) else {
            self.list.set_offer(false);
            return None;
        };
        of.content.clear();
        let now = entries_known(&self.status);
        let same = |l: &LookInside| l.of == of && l.among.is_some() && l.among == now;
        let counted = last.as_ref().is_some_and(same);
        self.look_inside = Some(LookInside {
            text,
            of: of.clone(),
            files: last.as_ref().and_then(|l| l.files),
            known: last.map_or(0, |l| l.known),
            among: now.filter(|_| counted),
        });
        self.list.set_offer(self.files_inside().is_some());
        (!counted).then_some(of)
    }

    /// The query line's text for `q`, the reading that fills the list: as typed, or with its
    /// words read on the other keyboard layout and the rest as it is. `None` when changing the
    /// words in the text gives another search, as when a filter's value holds one of them.
    fn text_of(&self, q: &Query) -> Option<String> {
        if !self.readings.swapped {
            return Some(self.line.text.clone());
        }
        let words = |q: &Query| -> Vec<String> {
            let words = q.terms.iter().chain(&q.excluded);
            words
                .map(|w| String::from_utf8_lossy(w).into_owned())
                .collect()
        };
        let mut line = self.line.clone();
        let typed = words(&line.query().ok()?);
        for (typed, read) in typed.iter().zip(&words(q)) {
            let at = line.text.to_ascii_lowercase().find(typed)?;
            line.text.replace_range(at..at + typed.len(), read);
        }
        (line.query().ok().as_ref() == Some(q)).then_some(line.text)
    }

    /// How many files the search offered (`look_inside`) would read.
    pub(crate) fn inside_counted(&mut self, files: Option<u64>) {
        if let Some(l) = &mut self.look_inside {
            l.files = files;
            l.among = entries_known(&self.status);
            self.list.set_offer(self.files_inside().is_some());
        }
    }

    /// The files a search for the words inside files would read, if there is one to offer: not
    /// those an index tells of.
    pub fn files_inside(&self) -> Option<u64> {
        let look = self.look_inside.as_ref()?;
        let files = look.files?.saturating_sub(look.known);
        (files > 0).then_some(files)
    }

    /// Offer to read the files that the run's index tells nothing of.
    pub(crate) fn offer_the_rest(&mut self) {
        if let Some(l) = &mut self.look_inside {
            l.known = self.group.known();
            self.list.set_offer(self.files_inside().is_some());
        }
    }

    /// Those files where no name matches: not before the index is complete, as names can still
    /// come.
    pub fn files_instead(&self) -> Option<u64> {
        let settled = matches!(self.status, Status::Ready { .. } | Status::ReadOnly(_));
        self.files_inside().filter(|_| settled)
    }

    /// Whether the list's last line, which looks inside files, is the one selected.
    pub(crate) fn on_offer(&self) -> bool {
        !self.on_lead() && self.top_at.is_none() && self.list.is_offer(self.list.selected)
    }

    /// Whether Enter looks inside files: on the list's last line, or once no name matches, nor
    /// comes close, on either keyboard layout.
    pub(crate) fn enter_looks_inside(&self) -> bool {
        // The counts of both readings say which fills the list.
        let read = |o: &Other| o.came && self.readings.main_count.is_some();
        let answered = self.list.similar_known()
            && self.list.inside_known()
            && self.readings.other.as_ref().is_none_or(read);
        self.list.is_offer(self.list.selected)
            || (self.list.is_empty()
                && !self.waiting()
                && answered
                && self.files_instead().is_some())
    }

    /// Look for the words inside files rather than in names.
    pub(crate) fn search_inside(&mut self) -> Task<Message> {
        if self.files_inside().is_none() {
            return Task::none();
        }
        if let Some(l) = &self.look_inside {
            self.line.text.clone_from(&l.text);
        }
        let search = self.add_filter(Filter::inside());
        Task::batch([search, operation::focus(self.query_id())])
    }

    /// Search with the reading the other keyboard layout gives, or back.
    pub(crate) fn swap_reading(&mut self) -> Task<Message> {
        if self
            .readings
            .other
            .as_ref()
            .is_some_and(|o| o.came && o.count.is_some_and(|n| n > 0))
        {
            self.readings.swapped = !self.readings.swapped;
            self.readings.chosen = true;
            return self.search();
        }
        Task::none()
    }

    /// The other reading's first rows and its count.
    pub(crate) fn side_came(&mut self, seq: u64, items: Vec<Item>, count: u64) -> Task<Message> {
        if seq == self.seq {
            // Read, and nothing more is asked of it.
            let_go(self.run.side.take());
            if let Some(o) = &mut self.readings.other {
                o.items = items;
                o.count = Some(count);
                o.came = true;
            }
            return self.settle_reading();
        }
        Task::none()
    }

    /// Order the results another way.
    pub(crate) fn set_order(&mut self, o: Order) -> Task<Message> {
        // A new order starts at its first row: the selected entry is somewhere else
        // in it, and finding it would mean counting the rows before it.
        if self.order != o {
            self.order = o;
            return self.search();
        }
        Task::none()
    }

    /// How far a search is that is waited for, or that reads files; whether that changed.
    pub(crate) fn tick_reading(&mut self) -> bool {
        if let Some(w) = &self.space {
            // It asks how far as it is drawn.
            return w.waiting();
        }
        let handle = self.run.handle.as_ref();
        let searching = handle.filter(|_| self.waiting());
        let searching = searching.and_then(|h| h.progress());
        let reading = handle.and_then(|h| h.content_progress());
        let long = reading.is_some_and(|p| !p.done);
        let now = (searching, reading, long);
        let run = &mut self.run;
        let changed = now != (run.searching, run.reading, run.reads_long);
        (run.searching, run.reading, run.reads_long) = now;
        changed
    }

    /// Stop a search inside files, keeping what it found.
    pub(crate) fn stop_reading(&mut self) -> Task<Message> {
        // Stopped, it is not read again once the index is complete either.
        self.run.inside_early = false;
        if let Some(h) = &self.run.handle {
            h.cancel();
            self.run.reading = h.content_progress();
        }
        Task::none()
    }

    /// Whether the window asks before it reads many files: Enter reads them.
    pub(crate) fn asks_to_read(&self) -> bool {
        self.run.reading.is_some_and(|p| p.held)
    }

    /// Read the files although there are many.
    pub(crate) fn read_anyway(&mut self) -> Task<Message> {
        if let Some(h) = &self.run.handle {
            h.consent();
            self.run.reading = h.content_progress();
            // The same search run again (typed again, or once the index is complete)
            // reads without asking.
            self.consented = Some(h.query().clone());
            self.list.growing = true;
            return self.fetch();
        }
        Task::none()
    }

    /// How many results of each type there are.
    pub(crate) fn counts_came(&mut self, seq: u64, counts: TypeCounts) -> Task<Message> {
        if seq == self.seq {
            self.run.reading = self.run.handle.as_ref().and_then(|h| h.content_progress());
            self.run.error = self.run.handle.as_ref().and_then(|h| h.too_large());
            self.run.count_bound = None;
            self.counts = Some(counts);
            // The run's own type, not the tab's: a tab switch may not have re-run yet.
            let kind = self.run.handle.as_ref().and_then(|h| h.query().file_type);
            let n = kind.map_or(counts.all, |t| counts.get(t));
            self.list.set_total(n as usize);
            self.readings.main_count = Some(n);
            self.shown_main_count = Some(n);
            // The last rows may have come long before the last file was read.
            let slow = self.look_slow();
            return Task::batch([self.fetch(), self.settle_reading(), slow]);
        }
        Task::none()
    }
}

/// How many entries a complete index has; 0 for one that follows no changes.
fn entries_known(status: &Status) -> Option<u64> {
    match status {
        Status::Ready { entries, .. } => Some(*entries),
        s => (!status::index_partial(s)).then_some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;
    use engine::Progress;

    #[test]
    fn a_similar_top_hit_says_why_and_marks_its_letters() {
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("report.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let at = now() - 9000;
        for k in 0..3 {
            engine.record_use_at(&dir.join("report.txt"), engine::Use::Open, "rprt", at + k);
        }
        let mut app = App::blank(engine);
        let _ = app.update(Message::QueryChanged("rprt".into()));
        let (seq, h) = (app.seq, app.run.handle.clone().unwrap());
        let words = app.list_words();
        let hits: Vec<TopItem> = app
            .engine
            .top_hits(&h, appcore::search::TOP_HITS)
            .into_iter()
            .map(|t| TopItem::of(t, &words))
            .collect();
        assert_eq!(hits.len(), 1);
        let _ = app.update(Message::TopHits { seq, hits });
        let top = app.selected_top().expect("the top hit takes the selection");
        assert_eq!(top.item.name, "report.txt");
        // The letters in order are marked, as in the similar section.
        assert_eq!(top.item.hits, vec![(0, 1), (2, 3), (4, 6)]);
        // The file was just written, so the line also says it changed.
        let why = app.why_line().unwrap();
        assert!(
            why.starts_with("Top hit: picked for \"rprt\" 3 times; Used 3 times, last 2 hours ago")
                && why.ends_with(" \u{b7} letters in order"),
            "{why}"
        );
    }

    #[test]
    fn apps_come_first_under_their_own_heading_and_say_what_they_are() {
        let dir = testkit::TempDir::new();
        let menu = dir.join("menu");
        std::fs::create_dir_all(menu.join("Games")).unwrap();
        std::fs::write(menu.join("Games").join("Solitaire.lnk"), "").unwrap();
        std::fs::write(
            menu.join("gedit.desktop"),
            "[Desktop Entry]\nType=Application\nName=Text Editor\nComment=Edit text files\n",
        )
        .unwrap();
        std::fs::write(dir.join("solitaire notes.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.use_app_folders(vec![menu.clone()]);
        engine.index_once();
        engine.record_use(&dir.join("solitaire notes.txt"), engine::Use::Open, "sol");
        let mut app = App::blank(engine);
        let _ = app.update(Message::QueryChanged("sol".into()));
        let (seq, h) = (app.seq, app.run.handle.clone().unwrap());
        let hits = top_rows(&app.engine, &h, &app.list_words(), app.order, true);
        let names: Vec<(&str, Top)> = hits.iter().map(|t| (t.item.name.as_str(), t.of)).collect();
        assert_eq!(
            names,
            [("Solitaire", Top::App), ("solitaire notes.txt", Top::Hit)]
        );
        // Largest first, the file is a row like any other; the app still is no row at all.
        let hits_largest = top_rows(&app.engine, &h, &app.list_words(), Order::LARGEST, true);
        assert_eq!(hits_largest.len(), 1);
        assert_eq!(hits_largest[0].of, Top::App);
        let _ = app.update(Message::TopHits { seq, hits });
        let top = app.selected_top().expect("the app takes the selection");
        assert_eq!(top.item.folder, "Games");
        assert_eq!(top.item.type_label, "App");
        assert_eq!(top.item.hits, vec![(0, 3)]);
        assert_eq!(app.why_line().unwrap(), "An app from the system's menu");

        // type:app with no words lists the apps.
        let _ = app.update(Message::QueryChanged("tp:app".into()));
        let h = app.run.handle.clone().unwrap();
        let names: Vec<String> = top_rows(&app.engine, &h, &app.list_words(), app.order, true)
            .into_iter()
            .map(|t| t.item.name)
            .collect();
        assert_eq!(names, ["Solitaire", "Text Editor"]);
        // An app with no file has nothing to show in a folder.
        let mut row = Item::new(
            Row {
                name: "Calculator".into(),
                path: PathBuf::from(format!("{}Calc!App", engine::apps::SHELL_APPS)),
                ..row("/x")
            },
            &[],
        )
        .row;
        row.folder = PathBuf::new();
        assert!(matches!(
            act(Action::Reveal, &row),
            Acted::Notice(Some(n)) if n == "Calculator is an app with no file to show"
        ));
    }

    #[test]
    fn a_filter_on_an_attribute_not_indexed_says_so() {
        // An index without the last opened time: the default settings.
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("report.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        let _ = app.update(Message::QueryChanged("report da:2024".into()));
        assert!(
            app.run
                .refused
                .as_deref()
                .is_some_and(|r| r.contains("not indexed")),
            "{:?}",
            app.run.refused
        );
        let _ = app.update(Message::QueryChanged("report".into()));
        assert_eq!(app.run.refused, None);
    }

    #[test]
    fn an_order_by_an_attribute_the_index_stops_keeping_is_newest_again() {
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("report.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        let index = |marks: bool| {
            let mut s = engine.settings();
            s.attributes.flags = marks;
            engine.set_settings(s).unwrap();
            engine.index_now();
        };
        index(true);
        let mut app = App::blank(engine.clone());
        let _ = app.update(Message::QueryChanged("report".into()));
        let _ = app.update(Message::SortBy(Column::Marks));
        assert_eq!(app.order.label(), "Marked first");
        let _ = app.rerun();
        assert_eq!(app.order.label(), "Marked first", "while it is kept");
        app.table.columns.push(Column::Marks);
        assert!(app.table_layout(1000.0).shows(Column::Marks));
        index(false);
        let _ = app.rerun();
        assert_eq!(app.order, Order::NEWEST);
        assert!(!app.table_layout(1000.0).shows(Column::Marks));
        assert_eq!(app.run.refused, None);
        assert_eq!(app.run.handle.as_ref().unwrap().count(), 1);
        engine.shutdown();
    }

    #[test]
    fn a_window_reads_the_layouts_after_it_opens() {
        let (mut app, _dir) = two_layouts(&["top.txt"]);
        let layouts = std::mem::take(&mut app.keyboards.layouts);
        app.set_pairs();
        app.line.text = "אםפ".into();
        let _ = app.update(Message::LayoutsRead(layouts.clone()));
        let seq = app.seq;
        assert!(seq > 0, "searched again, with the other reading");
        let _ = app.update(Message::LayoutsRead(layouts));
        assert_eq!(app.seq, seq, "the same layouts change nothing");
    }

    /// Reads `.txt` files from disk, for searches inside files in tests.
    struct Disk;

    impl engine::TextSource for Disk {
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
        ) -> Result<(), engine::Unread> {
            let text = std::fs::read_to_string(path).map_err(|_| engine::Unread::Refused)?;
            take(&text);
            Ok(())
        }
    }

    /// A window over a folder of text files, reading them with `Disk` under `guard`.
    fn reading_window(guard: engine::ContentGuard) -> (App, testkit::TempDir) {
        let dir = testkit::TempDir::new();
        for (name, text) in [
            ("a.txt", "Title\nThe budget for 2027\n"),
            ("b.txt", "nothing to see"),
            ("c.txt", "BUDGET again"),
            ("budget.md", "budget, but not read here"),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        engine.set_text_source(Some(Arc::new(Disk)), guard);
        (App::blank(engine), dir)
    }

    /// Answer the window's fetches as the worker does, until it asks for no more.
    fn answer_fetches(app: &mut App) {
        for _ in 0..1000 {
            let Some(r) = app.list.fetching.clone() else {
                return;
            };
            let h = app.run.handle.clone().unwrap();
            let more = h.content_progress().is_some_and(|p| !p.done);
            let rows = h.rows(r.start, r.len());
            let items = items_of(&h, r.start, rows, &[]);
            let _ = app.update(Message::Rows {
                seq: app.seq,
                offset: r.start,
                items,
                asked: r.len(),
                more,
            });
        }
        panic!("the window kept fetching");
    }

    #[test]
    fn a_search_inside_files_shows_its_rows_with_the_line_that_matched() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        let _ = app.update(Message::QueryChanged("content:budget".into()));
        assert!(app.list.quotes && app.list.growing);
        answer_fetches(&mut app);
        settle(&mut app);
        assert_eq!(app.list.total, 2);
        let got: Vec<(String, Option<String>)> = (0..2)
            .map(|i| app.list.get(i).unwrap())
            .map(|it| (it.name.clone(), it.quote.clone()))
            .collect();
        assert_eq!(
            got,
            [
                ("a.txt".to_string(), Some("The budget for 2027".to_string())),
                ("c.txt".to_string(), Some("BUDGET again".to_string())),
            ]
        );
        let p = app.run.reading.unwrap();
        assert!(p.done && p.read == 3 && p.found == 2, "{p:?}");
        assert!(!app.reading_files());
        // No similar names or top hits: the rows the files gave, in order.
        assert!(app.top.is_empty());
        // A plain search again: rows of one line, once they are here.
        let _ = app.update(Message::QueryChanged("budget".into()));
        assert!(app.list.quotes && app.run.reading.is_none());
        answer_fetches(&mut app);
        assert!(!app.list.quotes);
    }

    /// A type written in the query counts as one chosen from the menu does.
    #[test]
    fn the_bar_counts_the_files_of_a_type_typed_in_the_query() {
        let dir = testkit::TempDir::new();
        for name in ["a.png", "b.png", "notes.txt", "c.rs"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        let _ = app.update(Message::QueryChanged("type:image".into()));
        settle(&mut app);
        assert!(app.file_type().is_none(), "typed, not a token");
        assert!(app.counts.unwrap().all > 2);
        assert_eq!(view::result_count(&app), Some(2));
    }

    /// Type `words` and take in what the workers bring: the rows, the counts and how many files
    /// hold text.
    fn type_and_settle(app: &mut App, words: &str) {
        let _ = app.update(Message::QueryChanged(words.into()));
        answer_fetches(app);
        settle(app);
        app.list.set_similar(Vec::new());
        if let Some(of) = app.look_inside.as_ref().map(|l| l.of.clone()) {
            let (seq, files) = (app.seq, app.engine.files_to_read(&of));
            let _ = app.update(Message::Inside { seq, files });
        }
    }

    #[test]
    fn words_no_name_holds_are_looked_for_inside_files_with_enter() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        type_and_settle(&mut app, "2027");
        assert!(app.list.is_empty());
        assert_eq!(app.files_inside(), Some(3));
        // Not while a name could still match: in an index not complete, or among the similar.
        let ready = std::mem::replace(
            &mut app.status,
            Status::Indexing(Progress::listing(4, None)),
        );
        assert!(app.files_instead().is_none() && !app.enter_looks_inside());
        app.status = ready;
        app.list.restart(true);
        app.list.set_total(0);
        assert!(app.files_instead().is_some() && !app.enter_looks_inside());
        app.list.set_similar(Vec::new());
        let _ = app.update(Message::Open);
        // The words stay as typed, beside a token that says where they are looked for.
        assert_eq!(app.line.text, "2027");
        assert_eq!(app.line.filters, [Filter::inside()]);
        answer_fetches(&mut app);
        settle(&mut app);
        assert_eq!(app.list.total, 1);
        assert_eq!(app.list.get(0).unwrap().name, "a.txt");
        assert!(!app.list.has_offer(), "it looks inside already");
        // Other words are looked for there too, until the token goes.
        type_and_settle(&mut app, "budget");
        assert_eq!(app.list.total, 2);
        let _ = app.update(Message::RemoveFilter(Kind::Inside));
        assert!(app.run.reading.is_none());
    }

    #[test]
    fn the_last_line_of_the_list_looks_inside_files() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        type_and_settle(&mut app, "budget");
        assert_eq!((app.list.total, app.list.row_count()), (1, 2));
        let _ = app.update(Message::Move(1));
        assert!(app.list.is_offer(app.list.selected) && app.selected_item().is_none());
        // It stays in its place while the next letter's rows come.
        let _ = app.update(Message::QueryChanged("budge".into()));
        assert!(app.list.is_offer(1));
        type_and_settle(&mut app, "budget");
        let _ = app.update(Message::Click(1));
        assert_eq!(app.run.handle.as_ref().unwrap().query().content, ["budget"]);
        answer_fetches(&mut app);
        assert!(app.list.quotes);
    }

    /// The words are those of the reading in the list, and what else was typed stays.
    #[test]
    fn looking_inside_files_reads_the_words_on_the_layout_of_the_list() {
        for (typed, read) in [
            ("בה in:docs", Some("cv in:docs")),
            ("docs/בה", Some("docs/cv")),
            ("!טיוטה בה case:c", Some("!yhuyv cv case:c")),
            ("in:בה בה", None),
        ] {
            let (mut app, _dir) = two_layouts(&["docs/cv-2026.txt", "בה/docs/cv.txt", "a.txt"]);
            app.engine
                .set_text_source(Some(Arc::new(Disk)), Default::default());
            let task = app.update(Message::QueryChanged(typed.into()));
            run(&mut app, task);
            assert!(app.readings.swapped && app.list.total > 0, "{typed}");
            assert_eq!(app.list.has_offer(), read.is_some(), "{typed}");
            let _ = app.update(Message::SearchInside);
            assert_eq!(app.line.text, read.unwrap_or(typed));
            let content = &app.run.handle.as_ref().unwrap().query().content;
            assert_eq!(content.first().map(String::as_str), read.and(Some("cv")));
        }
    }

    #[test]
    fn files_to_look_inside_are_counted_again_once_the_index_changes() {
        let (mut app, dir) = reading_window(engine::ContentGuard::default());
        let ready = |entries| Status::Ready {
            entries,
            unsaved: None,
        };
        app.status = ready(4);
        type_and_settle(&mut app, "zebra");
        assert_eq!(app.files_inside(), Some(3));
        let known = |app: &App| app.look_inside.as_ref().unwrap().among.is_some();
        let _ = app.update(Message::QueryChanged("zebras".into()));
        assert!(known(&app), "other words, the same files");
        std::fs::write(dir.join("d.txt"), "zebra").unwrap();
        app.engine.index_once();
        app.status = ready(5);
        let _ = app.update(Message::QueryChanged("zebra".into()));
        assert!(!known(&app));
        type_and_settle(&mut app, "zebras");
        assert_eq!(app.files_inside(), Some(4));
    }

    #[test]
    fn looking_inside_files_is_offered_only_where_it_is_a_new_search() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        for words in ["content:budget", "a|b", "ext:txt ", "budget folder: "] {
            type_and_settle(&mut app, words);
            assert_eq!(app.files_inside(), None, "{words}");
            assert!(
                !app.list.has_offer() && !app.enter_looks_inside(),
                "{words}"
            );
            app.line = Default::default();
        }
        // The last search's are gone once a query cannot be read.
        type_and_settle(&mut app, "budget");
        assert!(app.list.has_offer());
        let _ = app.update(Message::QueryChanged("budget dm:soon".into()));
        assert!(app.files_inside().is_none() && !app.list.has_offer());
        // Nothing to read there.
        type_and_settle(&mut app, "budget ext:md ");
        assert_eq!((app.files_inside(), app.list.has_offer()), (None, false));
        app.line = Default::default();
        app.engine.set_text_source(None, Default::default());
        type_and_settle(&mut app, "budget");
        assert_eq!((app.files_inside(), app.list.has_offer()), (None, false));
    }

    /// `Disk` with an index of which files hold the word budget, but for `c.txt`; it counts what
    /// it reads.
    #[derive(Default)]
    struct Indexed(std::sync::atomic::AtomicUsize);

    impl engine::TextSource for Indexed {
        fn extensions(&self) -> &[&[u8]] {
            Disk.extensions()
        }

        fn text(
            &self,
            path: &Path,
            size: u64,
            modified: i64,
            stop: &dyn Fn() -> bool,
            take: &mut dyn FnMut(&str) -> bool,
        ) -> Result<(), engine::Unread> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Disk.text(path, size, modified, stop, take)
        }

        fn recall(
            &self,
            _: &[String],
            _: &(dyn Fn() -> bool + Sync),
        ) -> Option<Box<dyn engine::Recall>> {
            Some(Box::new(Indexed::default()))
        }

        fn recall_id(&self, path: &Path, _: u64, _: i64) -> u64 {
            let name = path.file_name().unwrap().as_encoded_bytes();
            name[0].into()
        }
    }

    impl engine::Recall for Indexed {
        fn of(&self, id: u64) -> engine::Recalled {
            match id as u8 {
                b'a' => engine::Recalled::Holds,
                b'b' => engine::Recalled::Lacks,
                _ => engine::Recalled::Unknown,
            }
        }
    }

    #[test]
    fn a_file_an_index_tells_of_is_read_for_its_line_once_its_row_shows() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        let source = Arc::new(Indexed::default());
        app.engine
            .set_text_source(Some(source.clone()), Default::default());
        let _ = app.update(Message::QueryChanged("content:budget".into()));
        answer_fetches(&mut app);
        settle(&mut app);
        let quotes = |app: &App| {
            let quote = |i| app.list.get(i).unwrap().quote.clone().unwrap();
            [0, 1].map(quote)
        };
        assert_eq!(app.list.total, 2);
        assert_eq!(quotes(&app), ["", "BUDGET again"]);
        assert_eq!(source.0.load(Ordering::Relaxed), 1);
        // As if the first message were lost: the rows come again, and their lines with them.
        app.list.put_quotes(0, Vec::new(), &[]);
        let task = app.fetch();
        run(&mut app, task);
        assert_eq!(quotes(&app), ["The budget for 2027", "BUDGET again"]);
        assert_eq!(source.0.load(Ordering::Relaxed), 2);
        // What the preview of one marks.
        let budget = crate::found::Find::new(&["budget".into()]);
        assert_eq!(app.found_by(), budget);
    }

    #[test]
    fn a_long_read_asks_first_and_a_rerun_does_not_ask_again() {
        let guard = engine::ContentGuard {
            files: 1,
            bytes: u64::MAX,
            ..Default::default()
        };
        let (mut app, _dir) = reading_window(guard);
        let _ = app.update(Message::QueryChanged("content:budget".into()));
        answer_fetches(&mut app);
        let h = app.run.handle.clone().unwrap();
        // The scan may still be listing when the first fetch comes back.
        let start = std::time::Instant::now();
        while !h.content_progress().unwrap().held {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
            let _ = app.update(Message::Tick);
            answer_fetches(&mut app);
        }
        let _ = app.update(Message::Tick);
        assert!(app.run.reading.unwrap().held);
        assert!(app.list.fetching.is_none(), "no fetch while it waits");
        assert_eq!(app.list.total, 0);
        let _ = app.update(Message::Open);
        answer_fetches(&mut app);
        settle(&mut app);
        assert_eq!(app.list.total, 2);
        // The same search again, as after a change on disk: it reads at once.
        let _ = app.update(Message::QueryChanged("content:budget ".into()));
        let h = app.run.handle.clone().unwrap();
        h.count();
        assert!(!h.content_progress().unwrap().held);
    }

    #[test]
    fn stop_ends_the_reading_and_keeps_what_it_found() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        let _ = app.update(Message::QueryChanged("content:budget".into()));
        let _ = app.update(Message::StopReading);
        answer_fetches(&mut app);
        assert!(app.run.reading.unwrap().done);
        assert!(!app.reading_files());
        assert!(!app.list.growing);
    }

    #[test]
    fn an_index_change_leaves_a_search_inside_files_reading_on() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        let _ = app.update(Message::QueryChanged("content:budget".into()));
        answer_fetches(&mut app);
        settle(&mut app);
        assert_eq!(app.list.total, 2);
        app.list.select(1);
        let before = app.run.handle.clone().unwrap();
        let _ = app.update(Message::EngineChanged);
        let after = app.run.handle.clone().unwrap();
        assert!(Arc::ptr_eq(&before, &after), "the scan goes on");
        assert!(app.list.fetching.is_none());
        assert_eq!(app.list.total, 2);
        assert_eq!(app.list.selected, 1);
    }

    #[test]
    fn a_search_inside_files_begun_while_indexing_runs_again_once_the_index_is_complete() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        app.status = Status::Indexing(Progress::Starting);
        let _ = app.update(Message::QueryChanged("content:budget".into()));
        answer_fetches(&mut app);
        let first = app.run.handle.clone().unwrap();
        let status = app.engine.status();
        assert!(
            !matches!(status, Status::Indexing(_) | Status::Idle),
            "{status:?}"
        );
        let _ = app.update(Message::EngineChanged);
        let second = app.run.handle.clone().unwrap();
        assert!(
            !Arc::ptr_eq(&first, &second),
            "read again over the whole index"
        );
        assert!(app.list.keep.is_none(), "from its first row");
        answer_fetches(&mut app);
        settle(&mut app);
        assert_eq!(app.list.total, 2);
        // Once only.
        let _ = app.update(Message::EngineChanged);
        assert!(Arc::ptr_eq(&second, app.run.handle.as_ref().unwrap()));
    }

    #[test]
    fn a_window_that_shows_no_results_searches_again_only_once_it_does() {
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("report-1.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine.clone());
        let task = app.update(Message::QueryChanged("report".into()));
        run(&mut app, task);
        assert_eq!(app.list.total, 1);
        let size = app.window_size();

        // Minimized: the change waits, and nothing keeps the index before it in memory.
        let _ = app.update(Message::Resized(Size::ZERO));
        assert_eq!(app.window_size(), Size::ZERO, "its old size is news");
        std::fs::write(dir.join("report-2.txt"), "x").unwrap();
        engine.index_once();
        let task = app.update(Message::EngineChanged);
        assert_eq!(task.units(), 0);
        assert!(app.run.handle.is_none());
        assert_eq!(app.catch_up().units(), 0);
        let _ = app.update(Message::Resized(size));
        assert_eq!(app.window_size(), size);
        let task = app.catch_up();
        assert!(app.run.handle.is_some());
        run(&mut app, task);
        assert_eq!(app.list.total, 2);
        assert_eq!(app.catch_up().units(), 0, "once");

        // The first view: only what it suggests is read again.
        app.first.suggested = vec![Opened {
            path: dir.join("report-1.txt"),
            at: 0,
            is_dir: false,
            latest: false,
        }];
        let task = app.update(Message::QueryChanged(String::new()));
        run(&mut app, task);
        assert!(app.home());
        let task = app.update(Message::EngineChanged);
        assert!(task.units() > 0);
        assert!(app.run.handle.is_none());
        run(&mut app, task);
        assert!(app.run.handle.is_none());
        // The filter menu counts the files of each type, so there the search runs.
        assert!(app.counts.is_none());
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        let task = app.catch_up();
        run(&mut app, task);
        assert!(app.home() && app.counts.is_some());
        let _ = app.update(Message::CloseMenu);
        // Minimized, what it suggests waits too.
        let _ = app.update(Message::Resized(Size::ZERO));
        assert_eq!(app.update(Message::EngineChanged).units(), 0);
        assert_eq!(app.catch_up().units(), 0);
        let _ = app.update(Message::Resized(size));
        assert!(app.catch_up().units() > 0);
        assert_eq!(app.catch_up().units(), 0, "once");
        let task = app.update(Message::QueryChanged("report".into()));
        assert_eq!(app.catch_up().units(), 0, "the search just begun is new");
        run(&mut app, task);
        assert_eq!(app.list.total, 2);
    }

    /// Nobody sees results behind the first view: no search runs there, at start or once the
    /// query is cleared, and the first key is a search like any other.
    #[test]
    fn nothing_is_searched_behind_the_first_view() {
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("report-1.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        let mut set = engine.settings();
        set.attributes.created = true;
        engine.set_settings(set).unwrap();
        engine.index_once();
        let mut app = App::blank(engine);
        let at_rest = |app: &App| {
            app.home() && app.run.handle.is_none() && app.counts.is_none() && !app.waiting()
        };
        let task = app.search();
        assert!(task.units() > 0, "what it suggests is read");
        run(&mut app, task);
        assert!(at_rest(&app));
        let created = app.fitting_now().has(Column::Created);
        assert!(created, "the Columns menu knows what the index has");
        assert_eq!(app.catch_up().units(), 0, "not later either");
        // A window that fits what it shows stays as tall as it was until there are rows.
        app.height = 333.0;
        let task = app.update(Message::QueryChanged("report".into()));
        assert_eq!(app.summon_height(), 333.0);
        run(&mut app, task);
        assert_ne!(app.summon_height(), 333.0);
        assert_eq!((app.list.total, app.counts.unwrap().all), (1, 1));

        // Cleared, it stops, and nothing is left of it: neither why it could not be read, nor
        // that it found nothing.
        for (q, error) in [("nothing-such", false), ("size:>abc", true)] {
            let task = app.update(Message::QueryChanged(q.into()));
            run(&mut app, task);
            assert!(app.list.is_empty() && app.run.error.is_some() == error);
        }
        let task = app.update(Message::ClearQuery);
        run(&mut app, task);
        assert!(at_rest(&app) && app.run.error.is_none());
        let _ = app.update(Message::QueryChanged("r".into()));
        assert!(!app.list.is_empty(), "not known yet");

        // The filter menu counts the files of each type.
        let task = app.update(Message::ClearQuery);
        run(&mut app, task);
        let _ = app.update(Message::OpenMenu(MenuKind::Status));
        assert_eq!(app.catch_up().units(), 0, "a menu that shows no results");
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        let task = app.catch_up();
        run(&mut app, task);
        assert!(app.home() && app.counts.is_some());
    }

    /// A search typed past stops, its other reading's too, which reads and counts as much.
    #[test]
    fn a_search_typed_past_stops_on_both_layouts() {
        let (mut app, _dir) = two_layouts(&["cv-2026.pdf", "גבהים.xlsx"]);
        let running = |app: &App| [&app.run.handle, &app.run.side].map(|h| h.clone().unwrap());
        let _ = app.update(Message::QueryChanged("cv".into()));
        let first = running(&app);
        let _ = app.update(Message::QueryChanged("cv-".into()));
        assert!(first.iter().all(|h| h.cancelled()));
        let second = running(&app);
        assert!(second.iter().all(|h| !h.cancelled()));
        // Nor does it go on behind the first view, or in a window put away.
        let _ = app.update(Message::ClearQuery);
        assert!(second.iter().all(|h| h.cancelled()) && app.run.side.is_none());
        let _ = app.update(Message::QueryChanged("cv".into()));
        let third = running(&app);
        let _ = app.update(Message::Resized(Size::ZERO));
        let _ = app.update(Message::EngineChanged);
        assert!(third.iter().all(|h| h.cancelled()) && app.run.side.is_none());
    }

    /// The other reading's count is right whether or not its first rows are all it has.
    #[test]
    fn the_other_reading_counts_past_its_first_rows() {
        let names: Vec<String> = (0..OTHER_ROWS + 2).map(|i| format!("בה-{i}.txt")).collect();
        for n in [1, OTHER_ROWS - 1, OTHER_ROWS, OTHER_ROWS + 2] {
            let mut files: Vec<&str> = names[..n].iter().map(String::as_str).collect();
            files.push("cv.pdf");
            let (mut app, _dir) = two_layouts(&files);
            let task = app.update(Message::QueryChanged("cv".into()));
            run(&mut app, task);
            let o = app.readings.other.as_ref().unwrap();
            assert_eq!(
                (o.count, o.items.len()),
                (Some(n as u64), n.min(OTHER_ROWS))
            );
            assert!(app.run.side.is_none(), "it holds nothing once read");
        }
    }

    /// The engine tells of a new status as it tells of a new index: only the latter runs the
    /// search again.
    #[test]
    fn a_new_status_alone_does_not_search_again() {
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("report-1.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine.clone());
        let task = app.update(Message::QueryChanged("report".into()));
        run(&mut app, task);
        let before = app.run.handle.clone().unwrap();
        engine.set_status(Status::CatchingUp(Progress::listing(7, None)));
        let task = app.update(Message::EngineChanged);
        assert_eq!(task.units(), 0);
        assert_eq!(
            app.status,
            Status::CatchingUp(Progress::listing(7, None)),
            "it shows"
        );
        assert!(Arc::ptr_eq(&before, app.run.handle.as_ref().unwrap()));

        std::fs::write(dir.join("report-2.txt"), "x").unwrap();
        engine.index_once();
        let task = app.update(Message::EngineChanged);
        run(&mut app, task);
        assert_eq!(app.list.total, 2);
    }

    /// What the first view reads again after a change is mostly what it shows: no frame then,
    /// but one for a status that changed with it.
    #[test]
    fn the_first_view_draws_only_what_is_new() {
        let dir = testkit::TempDir::new();
        let mut app = App::blank(Engine::new(vec![dir.to_path_buf()]));
        app.first.suggested = vec![Opened {
            path: dir.join("a"),
            at: 0,
            is_dir: false,
            latest: false,
        }];
        assert!(app.home());
        let again = |app: &App| {
            Message::Together(vec![
                Message::Past(app.line.past.clone()),
                Message::Suggested(app.first.suggested.clone()),
            ])
        };
        app.owes_frame = false;
        let same = again(&app);
        assert!(app.is_old_news(&same));
        let other = Message::Together(vec![Message::Suggested(Vec::new())]);
        assert!(!app.is_old_news(&other));
        app.engine
            .set_status(Status::CatchingUp(Progress::listing(7, None)));
        let _ = app.update(Message::EngineChanged);
        assert!(!app.is_old_news(&same), "the status is new");
        let _ = app.update(again(&app));
        assert!(app.is_old_news(&same), "and drawn once");
    }

    #[test]
    fn a_minimized_window_goes_on_reading_inside_files() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        let _ = app.update(Message::QueryChanged("content:budget".into()));
        answer_fetches(&mut app);
        let before = app.run.handle.clone().unwrap();
        let _ = app.update(Message::Resized(Size::ZERO));
        let _ = app.update(Message::EngineChanged);
        assert!(Arc::ptr_eq(&before, app.run.handle.as_ref().unwrap()));
    }

    #[test]
    fn a_path_pattern_too_large_to_test_says_so_once_the_search_has_tried_it() {
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("report.txt"), "x").unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        let task = app.update(Message::QueryChanged("path:regex:a.{20}b".into()));
        assert!(app.run.error.is_none(), "not tried on this thread");
        run(&mut app, task);
        let e = app.run.error.clone().expect("the reason");
        assert_eq!(
            (&e.word[..], e.reason),
            ("a.{20}b", "this path: pattern is too large")
        );
        assert_eq!(app.list.total, 0);
        let task = app.update(Message::QueryChanged("path:regex:rep.*t".into()));
        run(&mut app, task);
        assert!(app.run.error.is_none());
        assert_eq!(app.list.total, 1);
    }

    #[test]
    fn a_search_that_cannot_be_read_says_why_and_counts_nothing() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("zzz".into()));
        let _ = app.update(page(&app, 0, rows(0), false));
        let _ = app.update(Message::Counts {
            seq: app.seq,
            counts: TypeCounts::default(),
        });
        let texts = |app: &App| view::testing::texts(app, Size::new(1280.0, 800.0)).join("\n");
        assert!(texts(&app).contains("results"));
        let _ = app.update(Message::QueryChanged("size:>abc".into()));
        let said = texts(&app);
        assert!(said.contains("This search cannot be read"), "{said}");
        assert!(said.contains("\u{201c}size:>abc\u{201d}: "), "{said}");
        assert!(!said.contains("No matches"), "{said}");
        assert!(!said.contains("results"), "{said}");
    }

    #[test]
    fn what_changes_nothing_runs_no_search() {
        let mut app = app();
        let doc = Filter::parse("type:doc").unwrap();
        let _ = app.update(Message::AddFilter(doc.clone()));
        let seq = app.seq;
        for m in [
            Message::AddFilter(doc),
            Message::RemoveFilter(Kind::Size),
            Message::Order(app.order),
            Message::SetTwoLayouts(false),
            Message::Settings(settings::Msg::MatchAccents(false)),
            Message::Settings(settings::Msg::MergeCopies(false)),
        ] {
            let said = format!("{m:?}");
            let _ = app.update(m);
            assert_eq!(app.seq, seq, "{said}");
        }
        let _ = app.update(Message::ClearQuery);
        let seq = app.seq;
        let _ = app.update(Message::ClearQuery);
        assert_eq!(app.seq, seq, "nothing is left to clear");
    }

    /// The disk space window says how far it is, which only it knows.
    #[test]
    fn a_disk_space_window_that_adds_up_is_drawn_at_each_tick() {
        let engine = Engine::new(Vec::new());
        let (mut app, _) = App::space(engine, Theming::default(), None, String::new());
        assert!(app.waiting());
        app.changed = Shows::Nowhere;
        let _ = app.update(Message::Tick);
        assert_eq!(app.changed, Shows::Here);
    }

    #[test]
    fn a_held_search_inside_files_ticks_while_it_still_lists() {
        let (mut app, _dir) = reading_window(engine::ContentGuard::default());
        let held = engine::ContentProgress {
            held: true,
            candidates: 5000,
            ..Default::default()
        };
        app.run.reading = Some(held);
        assert!(app.reading_files(), "its size grows: the question says so");
        app.run.reading = Some(engine::ContentProgress {
            listed: true,
            ..held
        });
        assert!(!app.reading_files(), "its size is final: nothing moves");
    }

    #[test]
    fn in_finds_folders_named_in_other_scripts_typed_a_letter_at_a_time() {
        let (mut app, dir) = two_layouts(&["top.txt"]);
        for d in ["מסמכים", "Документы", "Σχέδια"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
            std::fs::write(dir.join(d).join("inner.txt"), "x").unwrap();
        }
        app.engine.index_once();
        // "ןמ:" is "in:" typed on the Hebrew layout.
        for full in [
            "in:מסמכים",
            "ןמ:מסמכים",
            "in:документы",
            "in:σχεδια",
            "in:מסמכים inner",
        ] {
            let mut typed = String::new();
            for c in full.chars() {
                typed.push(c);
                let _ = app.update(Message::QueryChanged(typed.clone()));
            }
            assert!(app.run.error.is_none(), "{full}: {:?}", app.run.error);
            assert!(
                app.line.text.starts_with("in:"),
                "{full}: {:?}",
                app.line.text
            );
            let h = app.run.handle.clone().unwrap();
            assert_eq!(h.count(), 1, "{full}");
            assert_eq!(h.rows(0, 1)[0].name, "inner.txt", "{full}");
        }
    }

    #[test]
    fn a_query_typed_on_the_wrong_layout_finds_what_it_meant() {
        let (mut app, _dir) = two_layouts(&["invoice-2026.pdf", "notes.txt"]);
        // `invoice` typed while the keyboard was on Hebrew.
        let _ = app.update(Message::QueryChanged("ןמהםןבק".into()));
        settle(&mut app);
        assert!(app.readings.swapped, "the English reading fills the list");
        let o = app.readings.other.as_ref().unwrap();
        assert_eq!(o.text, "invoice");
        assert_eq!((o.tag.as_str(), o.name.as_str()), ("EN", "English (US)"));
        assert_eq!(app.readings.main_count, Some(1));
        assert_eq!(app.list_words(), ["invoice"]);
        assert!(app.typed_found_nothing());
        assert_eq!(
            app.reading_heads(),
            None,
            "nothing as typed to show above the list"
        );
        // Typed on the right layout, the other reading finds nothing and shows nothing.
        let _ = app.update(Message::QueryChanged("invoice".into()));
        settle(&mut app);
        assert!(!app.readings.swapped);
        assert_eq!(app.readings.other.as_ref().unwrap().count, Some(0));
        assert_eq!(app.readings.main_count, Some(1));
    }

    #[test]
    fn both_readings_found_keep_the_typed_one_until_tab() {
        // `cv` on Hebrew keys is `בה`.
        let (mut app, _dir) = two_layouts(&["cv-2026.pdf", "גבהים.xlsx", "cvat.zip"]);
        let _ = app.update(Message::QueryChanged("cv".into()));
        settle(&mut app);
        assert!(!app.readings.swapped);
        assert_eq!(app.readings.main_count, Some(2));
        let o = app.readings.other.as_ref().unwrap();
        assert_eq!((o.text.as_str(), o.count), ("בה", Some(1)));
        assert_eq!(o.items.len(), 1);
        let heads = |words: [&str; 4]| {
            let [a, b, c, d] = words.map(str::to_string);
            Some([(a, b), (c, d)])
        };
        assert_eq!(
            app.reading_heads(),
            heads(["As Hebrew", "בה", "As typed", "cv"])
        );
        // Tab swaps, and the counts no longer choose until the query changes.
        let _ = app.update(Message::Key(Press::Tab));
        settle(&mut app);
        assert!(app.readings.swapped);
        assert_eq!(app.readings.main_count, Some(1));
        // The typed reading found something: it shows above the list, to swap back to.
        let o = app.readings.other.as_ref().unwrap();
        assert_eq!((o.count, o.items.len()), (Some(2), 2));
        assert!(!app.typed_found_nothing());
        assert_eq!(
            app.reading_heads(),
            heads(["As typed", "cv", "As Hebrew", "בה"])
        );
        let _ = app.update(Message::Key(Press::Tab));
        assert!(!app.readings.swapped);
    }

    #[test]
    fn typing_on_keeps_the_other_readings_rows_until_its_new_ones_come() {
        let (mut app, _dir) = two_layouts(&["cv-2026.pdf", "גבהים.xlsx", "cvat.zip"]);
        let _ = app.update(Message::QueryChanged("cv".into()));
        settle(&mut app);
        let heads = app.reading_heads();
        assert!(heads.is_some());
        let count = app.shown_main_count;
        // The next key's runs have not answered yet: what showed stays.
        let _ = app.update(Message::QueryChanged("cv ".into()));
        let o = app.readings.other.as_ref().unwrap();
        assert!(!o.came);
        assert_eq!((o.count, o.items.len()), (Some(1), 1));
        assert!(app.reading_heads().is_some(), "the block does not vanish");
        assert_eq!(app.shown_main_count, count);
        assert_eq!(
            app.readings.main_count, None,
            "nothing is decided on the last counts"
        );
        settle(&mut app);
        assert!(app.readings.other.as_ref().unwrap().came);
        // A swap does not keep the rows, which now fill the list.
        let _ = app.update(Message::Key(Press::Tab));
        assert!(app.readings.other.as_ref().unwrap().items.is_empty());
    }

    #[test]
    fn a_query_that_does_not_parse_shows_no_reading() {
        let (mut app, _dir) = two_layouts(&["cv-2026.pdf", "גבהים.xlsx"]);
        let _ = app.update(Message::QueryChanged("cv".into()));
        settle(&mut app);
        let _ = app.update(Message::Key(Press::Tab));
        settle(&mut app);
        assert!(app.readings.swapped && app.readings.other.is_some());
        let _ = app.update(Message::QueryChanged("cv size:zz".into()));
        assert!(app.run.error.is_some());
        assert!(app.readings.other.is_none());
        assert!(!app.readings.swapped && !app.readings.chosen);
        assert_eq!(app.readings.main_count, None);
    }

    #[test]
    fn a_run_starts_with_nothing_of_the_run_before() {
        let (mut app, _dir) = two_layouts(&["cv.pdf"]);
        let _ = app.update(Message::QueryChanged("cv".into()));
        settle(&mut app);
        app.run.count_bound = Some(9);
        app.run.searching = Some(500);
        app.run.scrolled_far = true;
        app.run.inside_early = true;
        let _ = app.update(Message::QueryChanged("cv size:zz".into()));
        let run = &app.run;
        assert!(run.error.is_some() && run.handle.is_none());
        assert!(run.count_bound.is_none() && run.searching.is_none());
        assert!(!run.scrolled_far && !run.inside_early);
        let _ = app.update(Message::QueryChanged("cv".into()));
        settle(&mut app);
        assert!(app.run.error.is_none() && app.run.handle.is_some());
    }

    /// US English again, as a second Latin layout.
    fn uk() -> engine::layout::Layout {
        engine::layout::Layout {
            id: "gb".into(),
            name: "English (UK)".into(),
            ..engine::layout::tables::us()
        }
    }

    #[test]
    fn filters_read_in_latin_whichever_two_layouts_are_chosen() {
        let (mut app, _dir) = two_layouts(&["report.pdf"]);
        app.keyboards.layouts.push(uk());
        app.keyboards.layout_ids = vec!["us".into(), "gb".into()];
        app.set_pairs();
        assert_eq!(app.keyboards.pair_ids(), ["us", "gb"]);
        // The leading colon completes on two Latin layouts.
        let _ = app.update(Message::QueryChanged(":ext:pdf ".into()));
        assert_eq!(words(&app), ["ext:pdf"]);
        assert_eq!(app.line.text, "");
        // And a filter typed on Hebrew still reads on the first Latin layout installed.
        let _ = app.update(Message::QueryChanged("דןזק:>10צנ ".into()));
        assert_eq!(words(&app), ["ext:pdf", "size:>10mb"]);
    }

    #[test]
    fn a_pick_drops_a_layout_no_longer_installed_first() {
        let (mut app, _dir) = two_layouts(&["report.pdf"]);
        app.keyboards.layouts.push(uk());
        app.keyboards.layout_ids = vec!["us".into(), "gone".into()];
        app.set_pairs();
        // The pair in use is the default: US English and Hebrew.
        assert_eq!(app.keyboards.pair_ids(), ["us", "il"]);
        let _ = app.update(Message::PickLayout("gb".into()));
        // The pick replaces the one of those chosen longer ago, not the one not installed.
        assert_eq!(app.keyboards.layout_ids, ["il", "gb"]);
        assert_eq!(app.keyboards.pair_ids(), ["il", "gb"]);
    }

    #[test]
    fn pasted_direction_marks_neither_stop_a_match_nor_hide_a_filter() {
        let dir = testkit::TempDir::new();
        for n in ["שלום.text", "report שלום.pdf", "notes.txt"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        let count = |app: &App| app.run.handle.as_ref().unwrap().count();
        // As a page or a chat copies a Hebrew word: wrapped in right-to-left marks.
        let _ = app.update(Message::QueryChanged("\u{200f}שלום\u{200f}".into()));
        assert_eq!(app.line.text, "שלום");
        assert_eq!(count(&app), 2);
        assert_eq!(app.list_words(), ["שלום"]);
        // Every kind, around and inside the words, and a filter that only reads as one
        // without them.
        let _ = app.update(Message::QueryChanged(
            "\u{2067}report\u{2069} \u{202b}של\u{202c}ום\u{61c} \u{200e}ext:\u{202d}pdf\u{202a} "
                .into(),
        ));
        assert_eq!(words(&app), ["ext:pdf"]);
        assert_eq!(app.line.text, "report שלום ");
        assert_eq!(count(&app), 1);
        // The Filter menu's field too.
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        let _ = app.update(Message::MenuQuery("\u{200e}.pdf".into()));
        assert_eq!(app.shown_entries()[0].name, "ext .pdf");
    }

    #[test]
    fn with_the_setting_off_only_the_typed_query_runs() {
        let (mut app, _dir) = two_layouts(&["invoice.pdf"]);
        let _ = app.update(Message::SetTwoLayouts(false));
        let _ = app.update(Message::QueryChanged("ןמהםןבק".into()));
        assert!(app.readings.other.is_none());
        // Filter words still read on the Latin layout: `ext:pdf` typed on Hebrew.
        let _ = app.update(Message::QueryChanged("קסא:פגכ ".into()));
        assert_eq!(words(&app), ["ext:pdf"]);
    }

    #[test]
    fn the_history_keeps_the_words_then_the_filters() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("dm:7d invoice ".into()));
        let kept = |app: &App| app.typed_for_history(app.readings.list_typed(&app.line.text));
        assert_eq!(kept(&app), "invoice dm:7d");
        // Not the texts it looks for, which would be another search.
        let _ = app.update(Message::QueryChanged("draft|final re*rt".into()));
        assert_eq!(kept(&app), "draft|final re*rt dm:7d");
        let _ = app.update(Message::QueryChanged("".into()));
        assert_eq!(kept(&app), "", "filters alone are not a search to offer");
    }

    /// A count of the places begun during a walk, still under way when the walk ends, is
    /// followed by another once it is in: the one under way counted the walk's half.
    #[test]
    fn a_count_begun_during_a_walk_is_done_again_after_it() {
        let mut app = app();
        app.status = Status::Indexing(Progress::listing(10, None));
        let _ = app.update(Message::OpenMenu(MenuKind::Status));
        assert!(
            app.counted.under_way(),
            "the first count began during the walk"
        );
        app.status = Status::Ready {
            entries: 20,
            unsaved: None,
        };
        let _ = app.update(Message::StatusRefresh);
        assert!(app.counted.under_way(), "still the first count, under way");
        let _ = app.update(Message::PlaceCounts(Ok(None)));
        assert!(!app.counted.under_way());
        let _ = app.update(Message::StatusRefresh);
        assert!(app.counted.under_way(), "counted again after the walk");
        let _ = app.update(Message::PlaceCounts(Ok(None)));
        let _ = app.update(Message::StatusRefresh);
        assert!(
            !app.counted.under_way(),
            "and not again while nothing walks"
        );
    }

    #[test]
    fn typed_filters_and_menu_filters_end_as_the_same_tokens() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("report dm:7d ".into()));
        assert_eq!(app.line.text, "report ");
        assert_eq!(words(&app), ["dm:7d"]);
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        // The menu lists each kind with its value; a kind opens a page of its choices.
        let size = app
            .shown_entries()
            .iter()
            .position(|e| e.name == "Size")
            .unwrap();
        let _ = app.update(Message::MenuRun(size));
        assert!(app
            .menu
            .as_ref()
            .is_some_and(|m| m.page == Some(Page::Filter(Kind::Size))));
        // Esc goes back to the kinds; Enter on Size opens its page again.
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.menu.as_ref().is_some_and(|m| m.page.is_none()));
        let _ = app.update(Message::MenuPage(Page::Filter(Kind::Size)));
        let over = app
            .shown_entries()
            .iter()
            .position(|e| e.name == "Over 100 MB")
            .unwrap();
        let _ = app.update(Message::MenuRun(over));
        assert_eq!(words(&app), ["dm:7d", "size:>100mb"]);
        assert_eq!(app.line.full(), "dm:7d size:>100mb report ");
        // Typed into the Filter menu's field, a filter word or ".ext" is an entry of its own.
        let _ = app.update(Message::OpenMenu(MenuKind::Filter));
        let _ = app.update(Message::MenuQuery(".pdf".into()));
        assert_eq!(app.shown_entries()[0].name, "ext .pdf");
        let _ = app.update(Message::Key(Press::Enter));
        assert_eq!(words(&app), ["dm:7d", "size:>100mb", "ext:pdf"]);
        let _ = app.update(Message::RemoveFilter(Kind::Size));
        assert_eq!(words(&app), ["dm:7d", "ext:pdf"]);
        assert!(app.line.query().is_ok());
    }

    #[test]
    fn filter_words_in_a_quoted_phrase_stay_words() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("\"report dm:7d\" ".into()));
        assert!(app.line.filters.is_empty());
        assert_eq!(app.line.text, "\"report dm:7d\" ");
        assert!(app.line.query().is_ok());
        let _ = app.update(Message::QueryChanged("\"notes dm:7d report\" ".into()));
        assert!(app.line.filters.is_empty());
    }
}
