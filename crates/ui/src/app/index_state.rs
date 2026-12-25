//! The state of the index and what the app itself takes, for the bottom bar and its panel.

use crate::*;

impl App {
    /// Read what the index takes in memory and on disk, for the settings screen.
    /// What takes the disk comes later, as a message.
    pub(crate) fn read_index_use(&mut self) -> Task<Message> {
        self.settings.index_memory = self.engine.index_memory();
        self.settings.app_memory = engine::private_resident_memory();
        self.settings.in_use = Some(self.engine.storage());
        self.settings.index_folder = self.engine.index_folder();
        if let Some(again) = &mut self.index_use {
            *again = true;
            return Task::none();
        }
        self.index_use = Some(false);
        let engine = self.engine.clone();
        let read = move || (engine.index_disk_use(), engine.hard_drive_need());
        // The next read waits for this one's answer.
        blocking(or_if_lost(read, (None, None)), |(bytes, need)| {
            Message::IndexDisk(bytes, need)
        })
    }

    /// Read the app's own use of the machine.
    pub(crate) fn sample_usage(&mut self) -> Task<Message> {
        self.usage = Some(self.sampler.sample(self.settings.index_disk.flatten()));
        match self.sampler.disk_due(self.engine.generation()) {
            true => self.read_index_use(),
            false => Task::none(),
        }
    }

    /// Keep the walk's clock while one runs. Once it ends, the speed chosen for it goes back
    /// to Auto; the status panel stays open, without the speeds.
    pub(crate) fn follow_walk(&mut self) {
        match self.status {
            Status::Indexing { entries } | Status::CatchingUp { entries } => {
                self.walk_clock
                    .get_or_insert_with(pace::Clock::default)
                    .see(Instant::now(), entries);
            }
            _ => {
                if self.walk_clock.take().is_some() && self.engine.speed() != Speed::Auto {
                    self.engine.set_speed(Speed::Auto);
                }
                if let Some(m) = self.menu.as_mut().filter(|m| m.kind == MenuKind::Status) {
                    m.at = 0;
                }
            }
        }
    }

    /// Whether a walk runs: the first index, or catching up.
    pub fn walking(&self) -> bool {
        matches!(
            self.status,
            Status::Indexing { .. } | Status::CatchingUp { .. }
        )
    }

    /// Whether the status menu is open, whose panel `refresh_status` keeps fresh.
    pub fn status_open(&self) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| m.kind == MenuKind::Status)
    }

    /// Read the engine's facts for the open status panel, and the app's own use; count the
    /// entries beneath each place when they were not counted yet, or a walk (a share's rescan
    /// too) has ended since the last count began.
    pub(crate) fn refresh_status(&mut self) -> Task<Message> {
        if !self.status_open() {
            // Its sheet may still be on its way out, and clears it once gone.
            if self.leaving.is_none() {
                self.status_panel = None;
            }
            return Task::none();
        }
        let usage = self.sample_usage();
        let walking = self.walking();
        let panel = self.status_panel.get_or_insert_with(status::Panel::default);
        panel.overview = self.engine.overview();
        let walking = walking || panel.overview.walk.is_some();
        // Kept until a count begins after the walk's end: one under way now began during it.
        panel.recount |= panel.walking && !walking;
        panel.walking = walking;
        if !(panel.counts.is_none() || panel.recount) || self.counting {
            return usage;
        }
        panel.recount = false;
        self.counting = true;
        let engine = self.engine.clone();
        let mut places = engine.roots();
        for s in &panel.overview.shares {
            if !places.contains(&s.path) {
                places.push(s.path.clone());
            }
        }
        let count = move || engine.place_counts(&places);
        // The next count waits for this one's answer.
        let counts = blocking(or_if_lost(count, Vec::new()), Message::PlaceCounts);
        Task::batch([usage, counts])
    }

    /// The speed menu's line: found so far, how fast, and how long is left when the walk can
    /// tell how many it will find.
    pub fn walk_line(&self) -> String {
        if let Some(r) = self.reading {
            return crate::status::reading_words(r);
        }
        let entries = match self.status {
            Status::Indexing { entries } | Status::CatchingUp { entries } => entries,
            _ => 0,
        };
        let rate = self.walk_clock.as_ref().and_then(pace::Clock::rate);
        pace::head(entries, self.engine.walk_expected(), rate)
    }

    /// The index changed, or what it is doing did.
    pub(crate) fn engine_changed(&mut self) -> Task<Message> {
        // Asked before the status, so that a `Ready` read with it is the one after
        // the walk it reports on.
        let follows = self.engine.follows_settings();
        let said = |app: &App| {
            let (_, _, words, why) = crate::bar::state(app);
            (words, why)
        };
        let before = said(self);
        self.status = self.engine.status();
        self.reading = engine::admin::reading().filter(|_| self.walking());
        self.owes_frame |= said(self) != before;
        self.follow_walk();
        self.settings.follow(&self.status, follows);
        if self.settings_open {
            // Another window's Columns menu may have changed them.
            self.settings.rebase(self.engine.settings());
            self.settings.engine_problem = self.engine.settings_problem();
        }
        self.missed |= self.away;
        let read = if self.settings_open && !self.away {
            self.settings.report = self.engine.walk_report();
            self.read_index_use()
        } else {
            Task::none()
        };
        if matches!(self.status, Status::CatchingUp { .. }) {
            startup::index_open();
        }
        if matches!(self.status, Status::Ready { .. }) {
            startup::mark("engine_ready");
        }
        if let Some(w) = &mut self.space {
            return w.changed(&self.engine);
        }
        // There is nothing to run again: the status is drawn at once.
        if self.no_search() {
            return read;
        }
        // A search inside files goes on, unseen or not: a change to the index does
        // not run it again.
        if self.unseen() && self.run.reading.is_none() {
            return Task::batch([read, self.fall_behind()]);
        }
        // Only the status changed: the same search would find the same again.
        let same = self
            .run
            .handle
            .as_ref()
            .is_some_and(|h| self.engine.is_current(h));
        if same && !self.run.inside_early {
            return read;
        }
        // Keep the selection by identity across the re-run.
        Task::batch([read, self.rerun_quietly()])
    }
}
