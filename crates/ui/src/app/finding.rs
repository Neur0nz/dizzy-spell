//! The find line of the preview pane: words looked for in the file it shows, how many matches
//! there are, and going from one to the next.
//!
//! The line stays from file to file until it is closed, so the results can be gone through with
//! the same words marked in each. What marks and scrolls is `found` and the views; what looks a
//! file through, off the interface thread, is `Previews::places`.

use crate::found::{At, Find, Marking};
use crate::preview::{Body, Found, Places, Preview};
use crate::*;

/// The find line, while it is open.
#[derive(Debug, Default)]
pub struct Finding {
    /// As typed. The words of a search inside files stand in it as it opens over a file that one
    /// found.
    pub text: String,
    find: Find,
    /// Whether what is typed goes to it.
    pub focused: bool,
    /// What is to be looked through for what, and whether that was done or is under way.
    of: Option<Look>,
    asked: bool,
    /// The number of the look under way, and of the selection as it began; 0 without one.
    look: u64,
    seq: u64,
    /// What it found, or, until it has (`due`), what the one before did.
    places: Option<Places>,
    due: bool,
    /// Which of those is the current one, and a number for each time one was chosen: it is
    /// scrolled to each time, also where it is the same.
    at: usize,
    step: u64,
}

/// What a look is for: the file, the sheet of it, how much of it was read where that is what is
/// looked through, and the words.
#[derive(Debug, Clone, PartialEq)]
struct Look {
    file: (PathBuf, u64, i64),
    part: Option<usize>,
    depth: usize,
    find: Find,
}

impl Look {
    fn of(p: &Preview, find: &Find) -> Look {
        Look {
            file: p.ask.file(),
            part: p.ask.part,
            depth: match p.body {
                Body::Lines(_) | Body::Pages(_) => 0,
                _ => p.ask.depth,
            },
            find: find.clone(),
        }
    }
}

impl Finding {
    /// How many matches there are, and whether more; nothing until it is known.
    pub fn count(&self) -> Option<(usize, bool)> {
        let places = self.places.as_ref()?;
        Some((places.at.len(), places.more))
    }

    /// Whether what `count` says is of other words, or of none, as these are still looked for.
    pub fn is_due(&self) -> bool {
        self.due || self.places.is_none()
    }

    /// Which one is the current one, from 1.
    pub fn number(&self) -> usize {
        self.at + 1
    }

    /// There is something else to look through, or for, than there was; the look under way, for
    /// that, is over.
    fn turn_to(&mut self, of: Option<Look>) {
        let last = std::mem::replace(&mut self.of, of);
        let pair = last.as_ref().zip(self.of.as_ref());
        let here = pair.is_some_and(|(a, b)| (&a.file.0, a.part) == (&b.file.0, b.part));
        let again = here && pair.is_some_and(|(a, b)| a.find == b.find);
        // The matches in another file, or on another sheet, are none here.
        if !here || self.find.is_empty() {
            (self.places, self.at) = (None, 0);
        }
        self.due |= !again;
        (self.asked, self.look) = (false, 0);
    }

    #[cfg(test)]
    pub fn look(&self) -> u64 {
        self.look
    }

    /// The current match. None while other words are looked for.
    fn current(&self) -> Option<At> {
        self.places
            .as_ref()
            .filter(|_| !self.due)?
            .at
            .get(self.at)
            .copied()
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// Open the line, or, where it is, go to the next match.
    Open,
    /// The words were changed.
    Text(String),
    /// To the next match, or the one before.
    Next(bool),
    /// The same by a button of the line, whose press took the focus from the field.
    Press(bool),
    Close,
    /// Typing goes to the line now, or no longer.
    Focus(bool),
    /// What look `.0` found; nothing where the file could not be read.
    Found(u64, Option<Box<Found>>),
}

impl App {
    /// The id of the find line's field.
    pub fn find_id(&self) -> iced::widget::Id {
        self.id("find", "summon-find", "space-find")
    }

    /// The find line, where the pane has it: over a file with text in it, or one that is still
    /// being read and may have.
    pub fn find_line(&self) -> Option<&Finding> {
        self.finding.as_ref().filter(|_| self.can_find())
    }

    /// Whether the pane is open on something that words can be found in.
    pub fn can_find(&self) -> bool {
        self.preview_on() && self.findable()
    }

    /// Whether the entry the pane shows, or would once it is opened, is such a one.
    pub fn findable(&self) -> bool {
        let Some(item) = self.pane_item().filter(|i| !i.row.is_dir && !i.page) else {
            return false;
        };
        match self.shown.as_ref().filter(|p| p.ask.path == item.row.path) {
            Some(p) => p.body.is_text(),
            None => self.pane_waits() && preview::Kind::of(&item.row.path).is_text(),
        }
    }

    /// What is marked in `p`, which the pane shows, and where it is to scroll.
    pub(crate) fn marks<'a>(&'a self, p: &'a Preview) -> view::Marks<'a> {
        let lit = self.listed.as_ref().map(|i| i.row.path.as_path());
        let Some(f) = self.find_line() else {
            return view::Marks {
                marking: Marking::of(&p.ask.find),
                at: self.preview_at,
                step: 0,
                places: None,
                lit,
            };
        };
        let on = f.current();
        let marking = Marking { find: &f.find, on };
        view::Marks {
            marking,
            at: on,
            step: f.step,
            places: Some(f.places.as_ref().unwrap_or(&NONE)),
            lit,
        }
    }

    pub(crate) fn find(&mut self, m: Msg) -> Task<Message> {
        match m {
            Msg::Open => return self.open_find(),
            Msg::Close => return self.close_find(),
            Msg::Text(text) => {
                if let Some(f) = &mut self.finding {
                    f.text = data::without_direction_controls(&text).into_owned();
                    f.find = Find::new(std::slice::from_ref(&f.text));
                }
            }
            Msg::Next(forward) => {
                let Some(f) = &mut self.finding else {
                    return self.same();
                };
                let n = f.count().map_or(0, |(n, _)| n);
                if n == 0 {
                    return self.same();
                }
                f.at = (f.at + if forward { 1 } else { n - 1 }) % n;
                f.step = number();
            }
            Msg::Press(forward) => {
                let next = self.find(Msg::Next(forward));
                // A finger's tap put the soft keyboard away, which leaves more of the file in
                // sight.
                let Some(f) = self.finding.as_mut().filter(|_| !system::touch()) else {
                    return next;
                };
                f.focused = true;
                return Task::batch([next, operation::focus(self.find_id())]);
            }
            Msg::Focus(on) => {
                if let Some(f) = &mut self.finding {
                    f.focused = on;
                }
                return self.same();
            }
            Msg::Found(look, found) => return self.found(look, found),
        }
        Task::none()
    }

    /// Open the line with the words that found the file in it, if any did, and all of it
    /// selected, so that typing replaces them. The pane opens with it.
    fn open_find(&mut self) -> Task<Message> {
        if let Some(f) = self.finding.as_ref().filter(|_| self.can_find()) {
            if f.focused {
                return self.find(Msg::Next(true));
            }
        }
        let pane = match self.findable() && !self.preview_on() && !self.paged() {
            true => self.update(Message::TogglePreview),
            false => Task::none(),
        };
        if !self.can_find() {
            return pane;
        }
        let find = self.found_by();
        let f = self.finding.get_or_insert_with(|| Finding {
            text: find.words().join(" "),
            find,
            ..Finding::default()
        });
        f.focused = true;
        system::show_keyboard();
        let id = self.find_id();
        let select = operation::select_all(id.clone());
        Task::batch([pane, operation::focus(id).chain(select)])
    }

    /// Close the line. The file stays where it is scrolled to, with the marks it had before.
    pub(crate) fn close_find(&mut self) -> Task<Message> {
        if self.finding.take().is_none() {
            return self.same();
        }
        self.previews.look(0);
        self.preview_at = None;
        self.back = None;
        self.to_query()
    }

    /// Look the file shown through for the words typed, unless that was done or is under way.
    /// Called after every message: whichever brings another file, or other words.
    pub(crate) fn follow_find(&mut self) -> Task<Message> {
        // A phone's page is opened for one entry at a time.
        if self.finding.is_some() && self.paged() && !self.page_shown() {
            self.finding = None;
            self.previews.look(0);
        }
        // The line goes from over a folder or a picture, and the focus with it.
        let gone = self.finding.as_ref().is_some_and(|f| f.focused) && !self.can_find();
        let focus = match self.finding.as_mut().filter(|_| gone) {
            Some(f) => {
                f.focused = false;
                self.to_query()
            }
            None => Task::none(),
        };
        let Some(f) = &mut self.finding else {
            return focus;
        };
        let shown = self.shown.as_ref().filter(|p| p.body.is_text());
        let of = shown.map(|p| Look::of(p, &f.find));
        if f.of != of {
            f.turn_to(of);
            self.previews.look(0);
        }
        // More of the file is being read, or another part of it, or it is on its way out: what
        // comes of that is looked through.
        if f.asked || f.find.is_empty() || self.asking.is_some() || self.pane_held() {
            return focus;
        }
        let (Some(f), Some(p)) = (&mut self.finding, shown) else {
            return focus;
        };
        (f.asked, f.look, f.seq) = (true, number(), self.preview_seq);
        let look = f.look;
        self.previews.look(look);
        let previews = self.previews.clone();
        let found = previews.places(p.clone(), f.find.clone(), look, f.seq);
        let found = Task::perform(found, move |found| {
            Message::Find(Msg::Found(look, found.map(Box::new)))
        });
        Task::batch([focus, found])
    }

    fn found(&mut self, look: u64, found: Option<Box<Found>>) -> Task<Message> {
        let (held, seq) = (self.pane_held(), self.preview_seq);
        let Some(f) = self.finding.as_mut().filter(|f| f.look == look) else {
            return self.same();
        };
        f.look = 0;
        let found = match found {
            Some(found) => *found,
            // Given up for another selection, though this file is still or again the one shown.
            None if f.seq != seq => {
                f.asked = false;
                return self.same();
            }
            None => Found::default(),
        };
        // Another part of the file is on its way, or another file: see `follow_find`.
        if found.deeper.is_some() && (held || self.asking.is_some()) {
            f.asked = false;
            return self.same();
        }
        let Found { places, deeper } = found;
        // Read further, Markdown may turn out to be nested too deep to lay out: it is lines then,
        // which are looked through as such.
        if matches!(&deeper, Some(p) if matches!(p.body, Body::Lines(_))) {
            self.show(deeper);
            return Task::none();
        }
        // From where the last words' match was, the first of these: with each letter typed the
        // file moves on only as far as it must. The same words again stay at their match.
        let last = f.places.as_ref().and_then(|p| p.at.get(f.at));
        let from = last.map_or((0, 0), |at| (at.row, if f.due { 0 } else { at.nth }));
        let next = places.at.partition_point(|at| (at.row, at.nth) < from);
        f.at = if next < places.at.len() { next } else { 0 };
        f.places = Some(places);
        if std::mem::take(&mut f.due) {
            f.step = number();
        }
        if let Some(deeper) = deeper {
            f.of = Some(Look::of(&deeper, &f.find));
            self.show(Some(deeper));
        }
        Task::none()
    }

    /// What `key` does with the find line open, or to open it.
    pub(crate) fn find_key(&mut self, key: Press) -> Option<Task<Message>> {
        if self.space.is_some() || !self.lists_files() {
            return None;
        }
        let open = self.find_line().is_some();
        let focused = open && self.finding.as_ref().is_some_and(|f| f.focused);
        let m = match key {
            Press::F3 if open => Msg::Next(true),
            Press::ShiftF3 if open => Msg::Next(false),
            Press::F3 | Press::ShiftF3 => Msg::Open,
            Press::Enter if focused => Msg::Next(true),
            Press::ShiftEnter if focused => Msg::Next(false),
            Press::Esc if focused => Msg::Close,
            // Back to the search, whose suggestions Tab would else write in unseen.
            Press::Tab | Press::ShiftTab if focused => {
                self.finding.as_mut()?.focused = false;
                return Some(self.to_query());
            }
            _ => return None,
        };
        Some(self.update(Message::Find(m)))
    }
}

/// A number not given before, for a look or a step: a line opened again starts at none that the
/// view has scrolled for already.
fn number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The matches of words still looked for.
static NONE: Places = Places::none();

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::testing::*;

    /// A window with these files in its list, the first of them read and shown in the pane.
    pub fn window(files: &[(&str, String)]) -> (App, testkit::TempDir) {
        let dir = testkit::TempDir::new();
        let rows = files.iter().map(|(name, holds)| {
            let f = dir.join(name);
            match name.ends_with(".pdf") {
                true => preview::tests::pdf_saying(&f, 60, |i| match i % 20 {
                    7 => "the budget and the budget",
                    _ => "nothing",
                }),
                false => std::fs::write(&f, holds).unwrap(),
            }
            row(&f.to_string_lossy())
        });
        let rows: Vec<Row> = rows.collect();
        let mut app = app();
        (app.width, app.height) = (1400.0, 800.0);
        let task = app.update(page(&app, 0, rows, false));
        run(&mut app, task);
        choose(&mut app, 0);
        (app, dir)
    }

    pub fn choose(app: &mut App, i: usize) {
        let task = app.update(Message::Select(i));
        run(app, task);
        assert!(app.shown.is_some());
    }

    fn say(app: &mut App, m: Msg) {
        let task = app.update(Message::Find(m));
        run(app, task);
    }

    fn key(app: &mut App, k: Press) {
        let task = app.update(Message::Key(k));
        run(app, task);
    }

    fn find(app: &mut App, words: &str) {
        key(app, Press::F3);
        say(app, Msg::Text(words.into()));
    }

    /// The current match's number, how many there are, and its row.
    fn at(app: &App) -> (usize, usize, Option<usize>) {
        let f = app.find_line().expect("the line");
        assert!(!f.is_due());
        let n = f.count().map_or(0, |(n, _)| n);
        (f.number(), n, f.current().map(|at| at.row))
    }

    fn text(lines: usize, with: &[usize]) -> String {
        let line = |i| match with.contains(&i) {
            true => "a budget\n",
            false => "nothing\n",
        };
        (0..lines).map(line).collect()
    }

    #[test]
    fn every_match_of_a_long_file_is_gone_through() {
        // The last is far beyond what the pane read.
        let (mut app, _dir) = window(&[("a.txt", text(60_000, &[3, 50, 59_000]))]);
        find(&mut app, "budget");
        assert_eq!(at(&app), (1, 3, Some(3)));
        key(&mut app, Press::F3);
        assert_eq!(at(&app), (2, 3, Some(50)));
        key(&mut app, Press::Enter);
        assert_eq!(at(&app), (3, 3, Some(59_000)));
        key(&mut app, Press::Enter);
        assert_eq!(at(&app), (1, 3, Some(3)), "round to the first");
        key(&mut app, Press::ShiftEnter);
        assert_eq!(at(&app), (3, 3, Some(59_000)));
        key(&mut app, Press::ShiftF3);
        assert_eq!(at(&app), (2, 3, Some(50)));
        // Another letter that matches there too stays there; words found nowhere find none.
        say(&mut app, Msg::Text("a budge".into()));
        assert_eq!(at(&app), (2, 3, Some(50)));
        say(&mut app, Msg::Text("budgie".into()));
        assert_eq!(at(&app), (1, 0, None));
        key(&mut app, Press::Enter);
        assert_eq!(at(&app), (1, 0, None));
    }

    #[test]
    fn the_words_stay_from_file_to_file() {
        let (mut app, _dir) = window(&[
            ("a.txt", text(90, &[3, 50])),
            ("b.md", "# The budget\n\nA *bud*get, and a budget.\n".into()),
            ("c.csv", "name,sum\nbudget,1\nrent,2\nbudgets,3\n".into()),
            ("d.png", "no picture".into()),
        ]);
        find(&mut app, "budget");
        key(&mut app, Press::F3);
        assert_eq!(at(&app), (2, 2, Some(50)));
        key(&mut app, Press::Down);
        assert_eq!(at(&app), (1, 3, Some(0)));
        for row in [1, 1, 0] {
            key(&mut app, Press::F3);
            assert_eq!(at(&app).2, Some(row));
        }
        key(&mut app, Press::Down);
        assert_eq!((at(&app).0, at(&app).1), (1, 2));
        assert!(app.finding.as_ref().unwrap().focused);
        // Over a file without text the line goes, and Enter opens the file again.
        key(&mut app, Press::Down);
        assert!(app.find_line().is_none());
        assert!(!app.finding.as_ref().unwrap().focused);
        key(&mut app, Press::Up);
        assert_eq!(at(&app).1, 2);
    }

    #[test]
    fn a_pdf_is_looked_through_whole() {
        let (mut app, _dir) = window(&[("a.pdf", String::new())]);
        find(&mut app, "budget");
        assert_eq!(at(&app), (1, 6, Some(7)));
        for page in [7, 27, 27, 47] {
            key(&mut app, Press::F3);
            assert_eq!(at(&app).2, Some(page));
        }
        let places = app.finding.as_ref().unwrap().places.as_ref().unwrap();
        assert_eq!(places.on_page(26).count(), 0);
        let nth: Vec<usize> = places.on_page(27).map(|(_, nth)| nth).collect();
        assert_eq!(nth, [0, 1]);
    }

    /// Of a document the pane shows what was read, so it is read on.
    #[test]
    fn a_document_is_read_on_to_its_matches() {
        let paragraphs: String = (0..1_500)
            .map(|i| {
                if i == 1_400 {
                    "a budget\n\n"
                } else {
                    "nothing\n\n"
                }
            })
            .collect();
        let (mut app, _dir) = window(&[("a.md", paragraphs)]);
        let depth = app.shown.as_ref().unwrap().ask.depth;
        assert!(app.shown.as_ref().unwrap().more);
        find(&mut app, "budget");
        assert_eq!(at(&app), (1, 1, Some(1_400)));
        assert!(app.shown.as_ref().unwrap().ask.depth > depth);
    }

    /// Nested deeper than can be laid out, but only further on than was read at first.
    #[test]
    fn markdown_that_turns_to_lines_is_looked_through() {
        let nested = "> ".repeat(80) + "deep\n\na budget\n";
        let (mut app, _dir) = window(&[("a.md", "nothing\n\n".repeat(1_400) + &nested)]);
        assert!(matches!(
            app.shown.as_ref().unwrap().body,
            Body::Markdown(_)
        ));
        find(&mut app, "budget");
        assert!(matches!(app.shown.as_ref().unwrap().body, Body::Lines(_)));
        assert_eq!(at(&app), (1, 1, Some(2_802)));
    }

    #[test]
    fn esc_closes_the_line_and_then_acts_as_before() {
        let (mut app, _dir) = window(&[("a.txt", text(90, &[3]))]);
        app.line.text = "a".into();
        find(&mut app, "budget");
        let Finding { focused, .. } = app.finding.as_ref().unwrap();
        assert!(focused);
        key(&mut app, Press::Esc);
        assert!(app.finding.is_none());
        assert_eq!(app.line.text, "a");
        // With the search in focus it clears that, and the line stays.
        find(&mut app, "budget");
        say(&mut app, Msg::Focus(false));
        key(&mut app, Press::Esc);
        assert!(app.finding.is_some() && app.line.text.is_empty());
    }

    /// Enter opens the file unless what is typed goes to the line.
    #[test]
    fn keys_go_to_the_line_only_in_focus() {
        let (mut app, _dir) = window(&[("a.txt", text(90, &[3, 4]))]);
        find(&mut app, "budget");
        say(&mut app, Msg::Focus(false));
        assert!(app.find_key(Press::Enter).is_none());
        assert!(app.find_key(Press::Tab).is_none());
        assert!(app.find_key(Press::F3).is_some());
        say(&mut app, Msg::Focus(true));
        key(&mut app, Press::Tab);
        assert!(!app.finding.as_ref().unwrap().focused);
    }

    #[test]
    fn the_line_opens_the_pane_and_only_over_text() {
        let (mut app, _dir) = window(&[("a.txt", text(90, &[3])), ("d.png", "no picture".into())]);
        let _ = app.update(Message::TogglePreview);
        assert!(!app.preview_on() && !app.can_find());
        key(&mut app, Press::F3);
        assert!(app.preview_on() && app.find_line().is_some());
        key(&mut app, Press::Esc);
        choose(&mut app, 1);
        key(&mut app, Press::F3);
        assert!(app.finding.is_none());
    }

    /// A look given up, or for the file before, changes nothing.
    #[test]
    fn only_the_newest_look_counts() {
        let (mut app, _dir) = window(&[("a.txt", text(90, &[3, 50])), ("b.txt", text(90, &[8]))]);
        find(&mut app, "budget");
        let old = app.update(Message::Find(Msg::Text("nothing".into())));
        let new = app.update(Message::Find(Msg::Text("a b".into())));
        run(&mut app, new);
        run(&mut app, old);
        assert_eq!(at(&app), (1, 2, Some(3)));
        let old = app.update(Message::Find(Msg::Text("nothing".into())));
        choose(&mut app, 1);
        run(&mut app, old);
        assert_eq!(at(&app).1, 89);
        say(&mut app, Msg::Text(String::new()));
        assert_eq!(app.finding.as_ref().unwrap().count(), None);
    }

    /// The look for the file before ends with it: what it read on of that does not come up over
    /// the one shown now, and gone back to, the file is looked through anew.
    #[test]
    fn a_look_ends_with_its_file() {
        let paragraphs = "nothing\n\n".repeat(1_400) + "a budget\n";
        let (mut app, _dir) = window(&[("a.md", paragraphs), ("d.png", "no picture".into())]);
        key(&mut app, Press::F3);
        let first = app.update(Message::Find(Msg::Text("budget".into())));
        choose(&mut app, 1);
        run(&mut app, first);
        let shown = &app.shown.as_ref().unwrap().ask.path;
        assert!(shown.ends_with("d.png"), "{shown:?}");
        let again = app.update(Message::Select(0));
        let _ = app.update(Message::Select(1));
        let back = app.update(Message::Select(0));
        run(&mut app, again);
        run(&mut app, back);
        assert_eq!(at(&app), (1, 1, Some(1_400)));
    }

    /// Given up for a new selection that was this file again, a look is made again; a file that
    /// cannot be read has no matches, and is not tried for ever.
    #[test]
    fn a_look_given_up_is_made_again() {
        let (mut app, _dir) = window(&[("a.txt", text(90, &[3]))]);
        key(&mut app, Press::F3);
        let _ = app.update(Message::Find(Msg::Text("budget".into())));
        let look = app.finding.as_ref().unwrap().look;
        app.preview_seq += 1;
        let again = app.update(Message::Find(Msg::Found(look, None)));
        assert!(app.finding.as_ref().unwrap().look > look);
        run(&mut app, again);
        assert_eq!(at(&app), (1, 1, Some(3)));
        let _ = app.update(Message::Find(Msg::Text("nothing".into())));
        let look = app.finding.as_ref().unwrap().look;
        let _ = app.update(Message::Find(Msg::Found(look, None)));
        assert_eq!(at(&app).1, 0);
        assert_eq!(app.finding.as_ref().unwrap().look, 0);
    }

    /// While more of the file is being read nothing is looked for, and then the words as they
    /// are by then, also where those are the ones from before.
    #[test]
    fn words_changed_and_changed_back_are_looked_for() {
        let (mut app, _dir) = window(&[("a.txt", text(90, &[3, 50]))]);
        find(&mut app, "budget");
        app.asking = app.shown.as_ref().map(|p| p.ask.clone());
        say(&mut app, Msg::Text("budgets".into()));
        say(&mut app, Msg::Text("budget".into()));
        assert!(app.finding.as_ref().unwrap().is_due());
        app.asking = None;
        let task = app.update(Message::Noop);
        run(&mut app, task);
        assert_eq!(at(&app), (1, 2, Some(3)));
    }

    /// Opened again, or gone to by a button, the match is scrolled to.
    #[test]
    fn each_step_scrolls() {
        let (mut app, _dir) = window(&[("a.txt", text(90, &[3]))]);
        let mut steps = Vec::new();
        for _ in 0..2 {
            find(&mut app, "budget");
            steps.push(app.finding.as_ref().unwrap().step);
            say(&mut app, Msg::Focus(false));
            say(&mut app, Msg::Press(true));
            let f = app.finding.as_ref().unwrap();
            assert!(f.focused, "the button gives the focus back");
            steps.push(f.step);
            key(&mut app, Press::Esc);
        }
        assert!(steps.is_sorted_by(|a, b| a < b), "{steps:?}");
    }
}
