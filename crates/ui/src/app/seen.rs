//! Whether what a search or the disk brought is what the window shows already.
//!
//! The same search runs again each time the index changes, and most changes are to files it
//! does not find. A frame costs as much as a scroll step, so none is drawn for results that
//! come back the same.

use crate::*;

/// What the messages of [`brings_results`] may change that shows.
#[derive(Debug, PartialEq)]
pub(crate) struct Seen {
    list: list::Outline,
    top: Vec<TopItem>,
    top_at: Option<usize>,
    counts: Option<TypeCounts>,
    /// The number over the list: the bound on it while it is unknown, and the last one known.
    count: (Option<u64>, Option<u64>),
    error: Option<ParseError>,
    refused: Option<String>,
    searching: Option<u32>,
    /// How far a search inside files is, what the bottom bar says of it, and whether it can be
    /// stopped there.
    reading: (
        Option<engine::ContentProgress>,
        Option<engine::ContentProgress>,
        bool,
    ),
    slow: bool,
    /// The number in the offer to look inside files, where that is in view: it goes up with each
    /// file that comes, whatever its name.
    inside: Option<u64>,
    going: usize,
    /// The other keyboard layout's reading: its text, count and first rows.
    other: Option<(String, Option<u64>, Vec<data::Item>)>,
    swapped: (bool, bool),
    suggested: Vec<Opened>,
    past: Vec<String>,
    /// The pane: the entry's path, whose preview is drawn in it, and whether it is the last
    /// entry's still.
    pane: (Option<PathBuf>, Option<usize>, bool),
}

/// Whether `m` brings what a search, the history or the preview's reader found.
fn brings_results(m: &Message) -> bool {
    use Message::*;
    if let Together(all) = m {
        return all.iter().all(brings_results);
    }
    matches!(
        m,
        Rows { .. }
            | TopHits { .. }
            | Similar { .. }
            | Counts { .. }
            | QuickCount { .. }
            | Inside { .. }
            | Side { .. }
            | Kept { .. }
            | Slow { .. }
            | Suggested(_)
            | Past(_)
            | Preview(..)
    )
}

impl App {
    /// What shows of the results now.
    pub(crate) fn seen(&self) -> Seen {
        let run = &self.run;
        let known = self.readings.main_count.is_some();
        let other = self.readings.other.as_ref();
        Seen {
            list: self.list.outline(),
            top: self.top.clone(),
            top_at: self.top_at,
            counts: self.counts,
            count: (run.count_bound.filter(|_| !known), self.shown_main_count),
            error: run.error.clone(),
            refused: run.refused.clone(),
            searching: run.searching,
            reading: (run.reading, self.reading_said(), self.reads_on()),
            slow: run.slow.is_some(),
            inside: self.files_inside().filter(|_| self.shows_offer()),
            going: self.going.len(),
            other: other.map(|o| (o.text.clone(), o.count, o.items.clone())),
            swapped: (self.readings.swapped, self.typed_found_nothing()),
            suggested: self.first.suggested.clone(),
            past: self.line.past.clone(),
            pane: (
                self.pane_item().map(|item| item.row.path.clone()),
                self.shown.as_ref().map(|p| Arc::as_ptr(p) as usize),
                self.pane_held(),
            ),
        }
    }

    /// Whether the offer to look inside files is in view: the list's last line, or, with no
    /// results, the empty state's button.
    fn shows_offer(&self) -> bool {
        let (_, end) = self.list.shown();
        end == 0 || self.list.is_offer(end - 1)
    }

    /// Before `m` is handled: what the window shows, if `m` may bring the same again (and is
    /// not itself one of several that are looked at together).
    pub(crate) fn seen_before(&self, m: &Message) -> Option<Seen> {
        (!self.comparing && brings_results(m)).then(|| self.seen())
    }

    /// After it: whether nothing changed, nor since the last frame drawn for a message, and no
    /// frame is owed for anything else. Both, because a frame that the pointer asked for may have
    /// shown what was in between.
    pub(crate) fn seen_again(&mut self, before: &Seen) -> bool {
        let drawn = self.drawn.take();
        let now = self.seen();
        now == *before && drawn.is_none_or(|drawn| drawn == now) && !self.owes_frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Whether `app` is to be drawn for `m`.
    fn draws(app: &mut App, m: Message) -> bool {
        app.changed = Shows::Nowhere;
        let _ = app.update(m);
        app.changed != Shows::Nowhere
    }

    /// A window that shows what it found for "report" among `names`.
    fn window(names: &[&str]) -> (App, testkit::TempDir) {
        let dir = testkit::TempDir::new();
        for name in names {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        assert!(draws(&mut app, Message::QueryChanged("report".into())));
        let found = found(&app);
        assert!(draws(&mut app, found));
        (app, dir)
    }

    /// The results of the run that is under way, in one message.
    fn found(app: &App) -> Message {
        let (seq, h) = (app.seq, app.run.handle.clone().unwrap());
        let rows = h.rows(0, list::PAGE).into_iter();
        Message::Together(vec![
            Message::Rows {
                seq,
                offset: 0,
                items: rows.map(|r| Item::new(r, &app.list_words())).collect(),
                asked: list::PAGE,
                more: false,
            },
            Message::TopHits { seq, hits: vec![] },
            Message::Counts {
                seq,
                counts: h.type_counts(),
            },
            Message::Similar { seq, items: vec![] },
        ])
    }

    /// The index changes; whether that draws, and whether what the search finds then does.
    fn change(app: &mut App) -> (bool, bool) {
        app.engine.index_once();
        let first = draws(app, Message::EngineChanged);
        let found = found(app);
        (first, draws(app, found))
    }

    #[test]
    fn a_file_the_search_does_not_find_draws_nothing() {
        let (mut app, dir) = window(&["report.txt", "notes.txt"]);
        std::fs::write(dir.join("other.txt"), "x").unwrap();
        let seq = app.seq;
        assert_eq!(change(&mut app), (false, false));
        assert!(app.seq > seq, "it searched again");
        std::fs::write(dir.join("report-2.txt"), "x").unwrap();
        assert_eq!(change(&mut app), (false, true));
        assert_eq!(app.list.total, 2);
        std::fs::write(dir.join("report.txt"), "longer than it was").unwrap();
        assert_eq!(change(&mut app), (false, true), "its size shows");
    }

    /// Some of what comes is drawn as it was before the search ran again, some is not: what was
    /// on screen is what counts.
    #[test]
    fn what_the_last_frame_showed_is_what_results_are_compared_with() {
        let (mut app, dir) = window(&["report.txt"]);
        std::fs::write(dir.join("other.txt"), "x").unwrap();
        app.engine.index_once();
        assert!(!draws(&mut app, Message::EngineChanged));
        // Changed since the last frame, by the run itself: the next result draws it.
        app.run.refused = Some("no".into());
        let found = found(&app);
        assert!(draws(&mut app, found));
    }

    /// The offer under the results counts every file there is to read: news only where it shows.
    #[test]
    fn the_offers_number_draws_only_while_it_is_in_view() {
        let names: Vec<String> = (0..50).map(|i| format!("report-{i}.txt")).collect();
        let (mut app, _dir) = window(&names.iter().map(String::as_str).collect::<Vec<_>>());
        app.list.height = 300.0;
        let more = |app: &mut App, files| {
            let seq = app.seq;
            draws(
                app,
                Message::Inside {
                    seq,
                    files: Some(files),
                },
            )
        };
        app.list.set_total(50);
        app.look_inside = Some(LookInside {
            text: "report".into(),
            of: engine::parse("ext:txt", 0).unwrap(),
            files: None,
            known: 0,
            among: None,
        });
        more(&mut app, 50);
        assert!(app.list.has_offer() && !app.shows_offer());
        assert!(!more(&mut app, 51), "under the edge of the list");
        app.list.scroll_by(1e6);
        assert!(app.shows_offer());
        assert!(more(&mut app, 52), "at the end of it");
        assert!(!more(&mut app, 52));
    }

    /// Where results are quick, a letter waits a moment and is drawn with them: also with ones
    /// that are the same as those of the letters before.
    #[test]
    fn a_typed_letter_is_drawn_with_quick_results() {
        let (mut app, _dir) = window(&["report.txt"]);
        let mut typed = |took: Duration, text: &str| {
            app.took.store(took.as_micros() as u64, Ordering::Relaxed);
            app.changed = Shows::Nowhere;
            let _ = app.update(Message::QueryChanged(text.into()));
            let letter = std::mem::take(&mut app.changed);
            let found = app.run.handle.is_some().then(|| found(&app));
            (letter, found.is_some_and(|m| draws(&mut app, m)))
        };
        assert_eq!(typed(HOLD, "repor"), (Shows::Here, true), "slow ones");
        assert_eq!(typed(HOLD / 2, "report"), (Shows::Soon, true));
        assert_eq!(typed(HOLD / 2, "report "), (Shows::Soon, true));
        assert_eq!(typed(HOLD / 2, "").0, Shows::Here, "nothing to wait for");
    }

    #[test]
    fn a_frame_owed_is_drawn_with_results_that_are_the_same() {
        let (mut app, _dir) = window(&["report.txt"]);
        let again = found(&app);
        assert!(!draws(&mut app, again.clone()));
        app.owes_frame = true;
        assert!(draws(&mut app, again.clone()));
        assert!(!draws(&mut app, again), "once");
    }

    /// A message that is not drawn, whatever else, leaves the frame owed.
    #[test]
    fn a_frame_owed_waits_for_a_message_that_is_drawn() {
        let (mut app, _dir) = window(&["report.txt"]);
        app.owes_frame = true;
        assert!(!draws(&mut app, Message::FollowKnown(0)));
        assert!(!draws(&mut app, Message::Noop));
        let again = found(&app);
        assert!(draws(&mut app, again));
    }

    #[test]
    fn results_of_a_search_typed_past_draw_nothing() {
        let (mut app, _dir) = window(&["report.txt"]);
        let past = found(&app);
        let _ = app.update(Message::QueryChanged("rep".into()));
        assert!(!draws(&mut app, past));
        let now = found(&app);
        assert!(draws(&mut app, now), "other letters are marked");
    }
}
