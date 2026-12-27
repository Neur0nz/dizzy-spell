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
    /// What the last look was for, and its number.
    looked: Option<Look>,
    look: u64,
    /// What it found, or, until it has (`due`), what the one before did.
    places: Option<Places>,
    due: bool,
    /// Which of those is the current one, and how often that was chosen: it is scrolled to each
    /// time, also where it is the same.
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
        let Some(f) = self.find_line() else {
            return view::Marks {
                marking: Marking::of(&p.ask.find),
                at: self.preview_at,
                step: 0,
                places: None,
            };
        };
        let on = f.current();
        let marking = Marking { find: &f.find, on };
        view::Marks {
            marking,
            at: on,
            step: f.step,
            places: Some(f.places.as_ref().unwrap_or(&NONE)),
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
                f.step += 1;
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
        self.to_query()
    }

    /// Look the file shown through for the words typed, unless that was done or is under way.
    /// Called after every message: whichever brings another file, or other words.
    pub(crate) fn follow_find(&mut self) -> Task<Message> {
        // A phone's page is opened for one entry at a time.
        if self.finding.is_some() && self.paged() && !self.page_shown() {
            self.finding = None;
        }
        // The line goes from over a folder or a picture, and the focus with it.
        let gone = self.finding.as_ref().is_some_and(|f| f.focused) && !self.can_find();
        if let Some(f) = self.finding.as_mut().filter(|_| gone) {
            f.focused = false;
            return self.to_query();
        }
        let shown = self.shown.as_ref().filter(|p| p.body.is_text());
        let (Some(f), Some(p)) = (&mut self.finding, shown) else {
            return Task::none();
        };
        let look = Look::of(p, &f.find);
        if f.looked.as_ref() == Some(&look) {
            return Task::none();
        }
        let last = f.looked.as_ref();
        let here = last.is_some_and(|l| (&l.file.0, l.part) == (&look.file.0, look.part));
        let again = here && last.is_some_and(|l| l.find == look.find);
        // The matches in another file, or on another sheet, are none here.
        if !here || f.find.is_empty() {
            (f.places, f.at) = (None, 0);
        }
        f.due |= !again;
        // More of the file is being read, or another part of it: that is looked through then.
        if self.asking.is_some() {
            return Task::none();
        }
        f.looked = Some(look);
        f.look = LOOKS.fetch_add(1, Ordering::Relaxed);
        self.previews.look(f.look);
        if f.find.is_empty() {
            return Task::none();
        }
        let look = f.look;
        let previews = self.previews.clone();
        let found = previews.places(p.clone(), f.find.clone(), look, self.preview_seq);
        Task::perform(found, move |found| {
            Message::Find(Msg::Found(look, found.map(Box::new)))
        })
    }

    fn found(&mut self, look: u64, found: Option<Box<Found>>) -> Task<Message> {
        let Some(f) = self.finding.as_mut().filter(|f| f.look == look) else {
            return self.same();
        };
        // A file that cannot be read has none.
        let Found { places, deeper } = found.map_or_else(Found::default, |f| *f);
        // From where the last words' match was, the first of these: with each letter typed the
        // file moves on only as far as it must. The same words again stay at their match.
        let last = f.places.as_ref().and_then(|p| p.at.get(f.at));
        let from = last.map_or((0, 0), |at| (at.row, if f.due { 0 } else { at.nth }));
        let next = places.at.partition_point(|at| (at.row, at.nth) < from);
        f.at = if next < places.at.len() { next } else { 0 };
        f.places = Some(places);
        if std::mem::take(&mut f.due) {
            f.step += 1;
        }
        if let Some(deeper) = deeper {
            if self.asking.is_some() {
                // Another part of the file is on its way, which is looked through in turn.
                f.looked = None;
            } else {
                f.looked = Some(Look::of(&deeper, &f.find));
                self.show(Some(deeper));
            }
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

/// The number of the next look: windows share nothing of a look, but a number tells them apart.
static LOOKS: AtomicU64 = AtomicU64::new(1);

/// The matches of words still looked for.
static NONE: Places = Places::none();

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    /// A window with these files in its list, the first of them read and shown in the pane.
    fn window(files: &[(&str, String)]) -> (App, testkit::TempDir) {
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

    fn choose(app: &mut App, i: usize) {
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
}
