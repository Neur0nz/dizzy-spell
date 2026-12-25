//! The field's caret, selection and edits, on text as the field lays it out.

use super::caret::{Caret, Cursor, Editor, Shape};
use super::value::Value;
use super::{mixed, padded, shape_of, stretches, strips, Paragraph};
use iced::advanced::text::{self, Paragraph as _};
use iced::{Pixels, Size};

/// `s` laid out as the field lays out its value: unbounded width, default alignment, in the
/// query's face with the window's fonts. The bundled fonts draw every character here, so what
/// other tests load into the shared font system (a system font for an emoji, say) changes
/// nothing.
fn laid(s: &str) -> Paragraph {
    crate::fonts::install();
    Paragraph::with_text(text::Text {
        content: s,
        bounds: Size::new(f32::INFINITY, 40.0),
        size: Pixels(16.0),
        line_height: text::LineHeight::default(),
        font: crate::SANS,
        align_x: text::Alignment::Default,
        align_y: iced::alignment::Vertical::Center,
        shaping: text::Shaping::Advanced,
        wrapping: text::Wrapping::default(),
    })
}

fn shape(v: &Value) -> Shape {
    shape_of(&laid(&v.to_string()), v.len())
}

/// A field holding `s` with the caret at logical position `at`.
struct F {
    value: Value,
    shape: Shape,
    cursor: Cursor,
}

impl F {
    fn new(s: &str, at: usize) -> F {
        let value = Value::new(s);
        let shape = shape(&value);
        let cursor = Cursor::at(shape.norm(Caret::at(at)));
        F {
            value,
            shape,
            cursor,
        }
    }

    fn home(s: &str) -> F {
        F::new(s, 0)
    }

    fn end(s: &str) -> F {
        let mut f = F::new(s, 0);
        f.cursor.home_end(&f.shape, true, false);
        f
    }

    fn step(&mut self, right: bool, select: bool) -> &mut Self {
        self.cursor.step(&self.shape, right, select);
        self
    }

    fn word(&mut self, right: bool, select: bool) -> &mut Self {
        self.cursor.word(&self.shape, &self.value, right, select);
        self
    }

    fn x(&self) -> f32 {
        self.shape.x(self.cursor.focus)
    }

    fn stop(&self) -> usize {
        self.shape.stop(self.cursor.focus)
    }

    fn index(&self) -> usize {
        self.cursor.index(&self.shape)
    }

    fn selected(&self) -> Option<String> {
        self.cursor
            .selection(&self.shape)
            .map(|set| self.value.pick(&set))
    }

    fn edit(&mut self, f: impl FnOnce(&mut Editor)) -> &mut Self {
        f(&mut Editor {
            value: &mut self.value,
            cursor: &mut self.cursor,
            shape: &self.shape,
        });
        self.shape = shape(&self.value);
        self
    }

    /// The caret x at each press of Right (or Left) from where it is, until it stops.
    fn walk(&mut self, right: bool) -> Vec<f32> {
        let mut xs = vec![self.x()];
        for _ in 0..=self.value.len() {
            let before = self.cursor;
            self.step(right, false);
            if self.cursor == before {
                break;
            }
            xs.push(self.x());
        }
        xs
    }

    /// The left x of the graphemes of `s` that `pick` takes.
    fn left_of(&self, pick: impl Fn(&str) -> bool) -> f32 {
        let boxes = self.shape.boxes();
        (0..self.value.len())
            .filter(|&g| pick(&self.value.pick(&[g])))
            .map(|g| boxes[g].left)
            .fold(f32::MAX, f32::min)
    }
}

fn hebrew(g: &str) -> bool {
    g.chars().any(crate::data::is_rtl)
}

fn increasing(xs: &[f32]) -> bool {
    xs.windows(2).all(|w| w[1] > w[0] + 0.5)
}

fn decreasing(xs: &[f32]) -> bool {
    xs.windows(2).all(|w| w[1] < w[0] - 0.5)
}

#[test]
fn english_moves_and_selects_as_before() {
    let s = "foo-bar baz";
    let mut f = F::home(s);
    // Right walks the logical positions one by one, left to right.
    let mut indices = vec![f.index()];
    for _ in 0..s.len() + 2 {
        f.step(true, false);
        indices.push(f.index());
    }
    assert_eq!(indices[..=s.len()], (0..=s.len()).collect::<Vec<_>>());
    assert_eq!(f.index(), s.len(), "Right stops at the end");
    assert!(increasing(&F::home(s).walk(true)));
    assert!(decreasing(&F::end(s).walk(false)));

    // Ctrl+arrows: iced's word ends and starts.
    let mut f = F::home(s);
    let mut ends = vec![];
    for _ in 0..4 {
        ends.push(f.word(true, false).index());
    }
    assert_eq!(ends, [3, 4, 7, 11]);
    let mut starts = vec![];
    for _ in 0..4 {
        starts.push(f.word(false, false).index());
    }
    assert_eq!(starts, [8, 4, 3, 0]);

    // Shift+Right selects the next letters; Left without Shift drops the selection at its left.
    let mut f = F::new(s, 1);
    f.step(true, true).step(true, true);
    assert_eq!(f.selected().as_deref(), Some("oo"));
    f.word(true, true);
    assert_eq!(f.selected().as_deref(), Some("oo-"));
    f.step(false, false);
    assert_eq!((f.index(), f.selected()), (1, None));
    // Shift+Home and Shift+End select to the ends.
    let mut f = F::new(s, 4);
    f.cursor.home_end(&f.shape, true, true);
    assert_eq!(f.selected().as_deref(), Some("bar baz"));
    f.cursor.home_end(&f.shape, false, true);
    assert_eq!(f.selected().as_deref(), Some("foo-"));
    // Typing replaces the selection; Backspace and Delete take one letter.
    f.edit(|e| e.insert("X"));
    assert_eq!((f.value.to_string().as_str(), f.index()), ("Xbar baz", 1));
    f.edit(|e| e.backspace());
    assert_eq!((f.value.to_string().as_str(), f.index()), ("bar baz", 0));
    f.edit(|e| e.delete());
    assert_eq!((f.value.to_string().as_str(), f.index()), ("ar baz", 0));
    assert!(!mixed(s));
}

#[test]
fn hebrew_moves_left_on_screen_with_left() {
    let s = "שלום עולם";
    // From the logical start (the right end) Left walks to the logical end (the left end).
    let mut f = F::home(s);
    let xs = f.walk(false);
    assert!(decreasing(&xs), "{xs:?}");
    assert_eq!(xs.len(), s.chars().count() + 1);
    assert_eq!(f.index(), s.chars().count());
    assert!(f.x() < 1.0, "the end of a Hebrew query is at its left edge");
    // And Right walks back to the start.
    let xs = f.walk(true);
    assert!(increasing(&xs), "{xs:?}");
    assert_eq!(f.index(), 0);
    // Ctrl+Left from the start: the end of the first word, then the end of the query.
    let mut f = F::home(s);
    assert_eq!(f.word(false, false).index(), 4);
    assert_eq!(f.word(false, false).index(), 9);
    assert_eq!(f.word(true, false).index(), 5);
    assert_eq!(f.word(true, false).index(), 0);
    // Shift+Left from the start selects the first letters.
    let mut f = F::home(s);
    f.step(false, true).step(false, true);
    assert_eq!(f.selected().as_deref(), Some("של"));
    assert!(!mixed(s));
    assert!(f.shape.rtl(f.cursor.focus));
}

#[test]
fn a_hebrew_query_runs_right_to_left_from_the_left_edge() {
    // The first strong letter is Hebrew: the English word sits left of it, as in dir=auto.
    let f = F::home("שלום ab");
    let heb = f.left_of(hebrew);
    let eng = f.left_of(|g| g.chars().all(|c| c.is_ascii_alphabetic()));
    assert!(eng < heb, "{eng} {heb}");
    assert!(eng < 1.0, "drawn from the left edge: {eng}");
    // The first strong letter is English: the Hebrew word sits right of it.
    let f = F::home("ab שלום");
    assert!(f.left_of(hebrew) > f.left_of(|g| g == "a"));
    assert!(f.left_of(|g| g == "a") < 1.0);
}

#[test]
fn mixed_text_walks_every_place_on_screen_once() {
    for s in ["ab אבג cd", "אבג ab דה", "a א b", "x1 שלום 23 y"] {
        let n = s.chars().count();
        let mut f = F::home(s);
        f.cursor = Cursor::at(f.shape.at_stop(0, false));
        let xs = f.walk(true);
        assert_eq!(xs.len(), n + 1, "{s}: {xs:?}");
        assert!(increasing(&xs), "{s}: {xs:?}");
        assert_eq!(f.stop(), n);
        let xs = f.walk(false);
        assert_eq!(xs.len(), n + 1, "{s}: {xs:?}");
        assert!(decreasing(&xs), "{s}: {xs:?}");
        assert_eq!(f.stop(), 0);
        assert!(mixed(s));
    }
}

#[test]
fn shift_arrows_select_what_is_drawn_in_mixed_text() {
    // "ab אבג" is drawn a, b, space, ג, ב, א.
    let mut f = F::home("ab אבג");
    f.step(true, false).step(true, false);
    assert_eq!(f.index(), 2);
    // Two to the right: the space and ג, logical positions 2 and 5.
    f.step(true, true).step(true, true);
    assert_eq!(f.cursor.selection(&f.shape), Some(vec![2, 5]));
    assert_eq!(f.selected().as_deref(), Some(" ג"));
    // Drawn as one stretch: the space's left to ג's right.
    let set = f.cursor.selection(&f.shape).unwrap();
    let runs = stretches(&f.shape, &set);
    assert_eq!(runs.len(), 1, "{runs:?}");
    let b = f.shape.boxes();
    assert!((runs[0].0 - b[2].left).abs() < 0.5 && (runs[0].1 - b[5].right).abs() < 0.5);
    // One more takes ב; back with Shift+Left gives it up again.
    f.step(true, true);
    assert_eq!(f.selected().as_deref(), Some(" בג"));
    f.step(false, true);
    assert_eq!(f.selected().as_deref(), Some(" ג"));
    // Left without Shift: the caret goes to the selection's left end, after "ab".
    f.step(false, false);
    assert_eq!((f.stop(), f.selected()), (2, None));
}

#[test]
fn dragging_selects_what_is_under_the_mouse() {
    let mut f = F::home("ab אבג cd");
    let b = f.shape.boxes().to_vec();
    // From the middle of "b" to the middle of ב: b, space, ג.
    let from = f.shape.hit((b[1].left + b[1].right) / 2.0 - 1.0);
    let to = f.shape.hit((b[4].left + b[4].right) / 2.0 - 1.0);
    f.cursor = Cursor::at(from);
    f.cursor.go(to, true);
    assert_eq!(f.selected().as_deref(), Some("b ג"));
}

#[test]
fn deleting_a_selection_in_two_pieces_takes_both() {
    let mut f = F::home("ab אבג");
    f.step(true, false)
        .step(true, false)
        .step(true, true)
        .step(true, true);
    f.edit(|e| e.delete());
    assert_eq!(f.value.to_string(), "abאב");
    assert_eq!(f.index(), 2);
    // Backspace and typing do the same, and the typed text goes where the first piece was.
    let mut f = F::home("ab אבג");
    f.step(true, false)
        .step(true, false)
        .step(true, true)
        .step(true, true);
    f.edit(|e| e.backspace());
    assert_eq!(f.value.to_string(), "abאב");
    let mut f = F::home("ab אבג");
    f.step(true, false)
        .step(true, false)
        .step(true, true)
        .step(true, true);
    f.edit(|e| e.insert("Z"));
    assert_eq!((f.value.to_string().as_str(), f.index()), ("abZאב", 3));
}

#[test]
fn ctrl_arrows_jump_by_words_on_screen() {
    // Drawn: a b ␠ ג ב א ␠ c d.
    let mut f = F::home("ab אבג cd");
    let stops: Vec<usize> = (0..4).map(|_| f.word(true, false).stop()).collect();
    assert_eq!(stops, [2, 6, 9, 9]);
    let stops: Vec<usize> = (0..4).map(|_| f.word(false, false).stop()).collect();
    assert_eq!(stops, [7, 3, 0, 0]);
    // With Shift: the Hebrew word alone, whole.
    let mut f = F::home("ab אבג cd");
    f.word(true, false);
    f.step(true, false);
    f.word(true, true);
    assert_eq!(f.selected().as_deref(), Some("אבג"));
}

#[test]
fn home_and_end_go_to_the_logical_ends() {
    let mut f = F::new("ab אבג cd", 4);
    f.cursor.home_end(&f.shape, true, false);
    assert_eq!(f.index(), 9);
    f.cursor.home_end(&f.shape, false, false);
    assert_eq!((f.index(), f.stop()), (0, 0));
    // In a Hebrew-first query the end is the left end of the line.
    let mut f = F::new("אבג ab", 2);
    f.cursor.home_end(&f.shape, true, false);
    assert_eq!(f.index(), 6);
    f.cursor.home_end(&f.shape, false, false);
    assert_eq!((f.index(), f.stop()), (0, 6));
}

#[test]
fn typing_hebrew_after_english_keeps_the_caret_at_the_new_letter() {
    let mut f = F::end("ab ");
    f.edit(|e| e.insert("א")).edit(|e| e.insert("ב"));
    assert_eq!(f.value.to_string(), "ab אב");
    // The caret is at ב's left edge, the left end of the Hebrew run, and leans on it.
    let b = f.shape.boxes()[4];
    assert!((f.x() - b.left).abs() < 0.5, "{} {b:?}", f.x());
    assert!(f.shape.rtl(f.cursor.focus));
    // Typing English then goes on from the end of the line.
    f.edit(|e| e.insert(" c"));
    assert!(!f.shape.rtl(f.cursor.focus));
    assert_eq!(f.stop(), 7);
}

#[test]
fn the_tick_follows_the_run_at_the_caret() {
    let mut f = F::home("ab אבג cd");
    assert!(mixed("ab אבג cd"));
    let mut dirs = vec![f.shape.rtl(f.cursor.focus)];
    for _ in 0..9 {
        f.step(true, false);
        dirs.push(f.shape.rtl(f.cursor.focus));
    }
    // After a, b and the space the run is English; after ג, ב, א Hebrew; then English.
    assert_eq!(
        dirs,
        [false, false, false, false, true, true, true, false, false, false]
    );
}

#[test]
fn a_selection_in_two_places_is_drawn_as_two_stretches() {
    let f = F::home("ab אבג");
    // "a" and "ג" are not side by side on screen; the space and ג are.
    assert_eq!(stretches(&f.shape, &[0, 5]).len(), 2);
    assert_eq!(stretches(&f.shape, &[2, 5]).len(), 1);
    assert_eq!(stretches(&f.shape, &[0, 1, 2, 3, 4, 5]).len(), 1);
}

#[test]
fn select_all_takes_everything_in_mixed_text() {
    for s in ["ab אבג", "אבג ab", "שלום"] {
        let mut f = F::home(s);
        f.cursor.select_all(&f.shape);
        assert_eq!(f.selected().as_deref(), Some(s));
    }
}

#[test]
fn an_empty_field_has_its_caret_at_the_left() {
    let mut f = F::home("");
    f.step(true, false).step(false, true).word(true, true);
    assert_eq!((f.index(), f.x(), f.selected()), (0, 0.0, None));
    f.edit(|e| e.backspace()).edit(|e| e.delete());
    assert_eq!(f.value.to_string(), "");
}

/// The caret placement of the patched `grapheme_position`, which the list and preview use for
/// shown names and paths (moved here from the old `guard` module).
mod caret_tests {
    use iced::advanced::text::{self, Paragraph as _};
    use iced::{Pixels, Size};

    // As the text input lays out its value: unbounded width, default alignment.
    type P = super::super::Paragraph;

    fn caret_xs(s: &str) -> Vec<f32> {
        let p = laid(s);
        let n = s.chars().count();
        (0..=n)
            .map(|i| p.grapheme_position(0, i).expect("a caret").x)
            .collect()
    }

    fn laid(s: &str) -> P {
        crate::fonts::install();
        P::with_text(text::Text {
            content: s,
            bounds: Size::new(f32::INFINITY, 40.0),
            size: Pixels(16.0),
            line_height: text::LineHeight::default(),
            font: crate::SANS,
            align_x: text::Alignment::Default,
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        })
    }

    /// The left and right edges of the characters of `s` that `pick` takes, as laid out.
    fn span_of(s: &str, pick: impl Fn(usize, char) -> bool) -> (f32, f32) {
        let xs = caret_xs(s);
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        for (i, c) in s.chars().enumerate() {
            if pick(i, c) {
                for x in [xs[i], xs[i + 1]] {
                    lo = lo.min(x);
                    hi = hi.max(x);
                }
            }
        }
        (lo, hi)
    }

    /// The characters of the `n`th piece of `s` between `sep`s (0 is the first).
    fn piece(s: &str, sep: char, n: usize) -> impl Fn(usize, char) -> bool + '_ {
        move |i, c| {
            c != sep
                && !matches!(c, '\u{200e}' | '\u{2068}' | '\u{2069}')
                && s.chars().take(i).filter(|&d| d == sep).count() == n
        }
    }

    #[test]
    fn hebrew_folders_side_by_side_keep_their_order() {
        let path = "/C:/ada/מסמכים/other things/מה קורה פה/שלום.text";
        let shown = crate::data::ltr_path(path);
        // Pieces 3, 4 and 5: מסמכים, other things, מה קורה פה; then שלום.text.
        let spans: Vec<_> = (3..=6)
            .map(|n| span_of(&shown, piece(&shown, '/', n)))
            .collect();
        for w in spans.windows(2) {
            assert!(w[0].1 <= w[1].0 + 0.5, "folders out of order: {spans:?}");
        }
        // Without the marks, the last two Hebrew pieces swap: the case being fixed.
        let plain: Vec<_> = (5..=6)
            .map(|n| span_of(path, piece(path, '/', n)))
            .collect();
        assert!(plain[0].0 > plain[1].0, "{plain:?}");
    }

    #[test]
    fn a_hebrew_name_keeps_its_extension_at_the_right_end() {
        let shown = crate::data::name_shown("שלום!.txt");
        let n = shown.chars().count();
        let ext = span_of(&shown, |i, _| i + 4 >= n);
        let word = span_of(&shown, |_, c| crate::data::is_rtl(c));
        assert!(ext.0 >= word.1 - 0.5, "{ext:?} {word:?}");
        // Caret edges cannot place a lone "!" between two runs; the screenshot check showed
        // it on the word's left, where a Hebrew reader ends the word.
    }

    #[test]
    fn an_english_sentence_keeps_its_order_around_a_hebrew_name() {
        let s = format!("{} holds 4 items", crate::data::isolated("מה קורה פה"));
        let name = span_of(&s, |_, c| crate::data::is_rtl(c));
        let words = span_of(&s, |_, c| c.is_ascii_alphanumeric());
        assert!(name.1 <= words.0 + 0.5, "{name:?} {words:?}");
    }

    #[test]
    fn the_caret_walks_right_in_latin_text() {
        let xs = caret_xs("abc");
        assert!(xs.windows(2).all(|w| w[1] > w[0]), "{xs:?}");
    }

    #[test]
    fn the_caret_walks_left_in_hebrew_text_and_ends_at_its_left_edge() {
        // As typed: each new letter goes to the left, and so does the caret.
        let xs = caret_xs("גרלחך");
        assert!(xs.windows(2).all(|w| w[1] < w[0]), "{xs:?}");
        assert!(
            xs[5] < 1.0,
            "the end of a Hebrew line is its left edge: {xs:?}"
        );
    }

    #[test]
    fn after_english_then_hebrew_the_caret_is_at_the_hebrew_run_s_left_edge() {
        // "ab אב": visually a, b, space, then ב א (the run reads right to left).
        let xs = caret_xs("ab אב");
        assert!(xs[1] > xs[0] && xs[2] > xs[1] && xs[3] > xs[2], "{xs:?}");
        // Before א is the right edge of the Hebrew run; past ב its left edge.
        assert!(xs[4] < xs[3], "{xs:?}");
        assert!(xs[5] < xs[4] && xs[5] > xs[2], "{xs:?}");
    }
}

#[test]
fn strips_cover_the_line_once_with_names_in_their_ink() {
    // Names out of order, one overlapping another and one past the line's end.
    let got = strips(
        &[(30.0, 40.0), (5.0, 10.0), (8.0, 12.0), (95.0, 120.0)],
        0.0,
        100.0,
        'v',
        'n',
    );
    assert_eq!(
        got,
        [
            (0.0, 5.0, 'v'),
            (5.0, 10.0, 'n'),
            (10.0, 12.0, 'n'),
            (12.0, 30.0, 'v'),
            (30.0, 40.0, 'n'),
            (40.0, 95.0, 'v'),
            (95.0, 100.0, 'n'),
        ]
    );
    assert_eq!(strips::<char>(&[], 0.0, 10.0, 'v', 'n'), [(0.0, 10.0, 'v')]);
    assert_eq!(
        strips(&[(0.0, 10.0)], 0.0, 10.0, 'v', 'n'),
        [(0.0, 10.0, 'n')]
    );
}

#[test]
fn marks_pad_but_never_meet() {
    // Far apart: the full pad. A space of 4 apart: half a pixel each way, a gap of 3 between.
    // Touching: each gives up 1.5 so the gap stays.
    assert_eq!(
        padded(&[(0, 10.0, 20.0), (1, 40.0, 50.0)]),
        [(8.0, 22.0), (38.0, 52.0)]
    );
    assert_eq!(
        padded(&[(0, 10.0, 20.0), (1, 24.0, 30.0)]),
        [(8.0, 20.5), (23.5, 32.0)]
    );
    assert_eq!(
        padded(&[(0, 10.0, 20.0), (1, 20.0, 30.0)]),
        [(8.0, 18.5), (21.5, 32.0)]
    );
    // Pieces of one mark (text of both directions) may meet.
    assert_eq!(
        padded(&[(0, 10.0, 20.0), (0, 20.0, 30.0)]),
        [(8.0, 22.0), (18.0, 32.0)]
    );
}

/// Holds what was cut or copied.
#[derive(Default)]
struct Board(Option<String>);

impl iced::advanced::Clipboard for Board {
    fn read(&self, _: iced::advanced::clipboard::Kind) -> Option<String> {
        self.0.clone()
    }
    fn write(&mut self, _: iced::advanced::clipboard::Kind, contents: String) {
        self.0 = Some(contents);
    }
}

/// Press a key in a field holding "abcd" with `selected` selected: what the field then holds,
/// if it changed, and the clipboard.
fn press(
    selected: std::ops::Range<usize>,
    key: iced::keyboard::Key,
    text: Option<&str>,
    modifiers: iced::keyboard::Modifiers,
) -> (Option<String>, Option<String>) {
    use iced::advanced::widget::operation::{Focusable, TextInput};
    use iced::advanced::widget::{Tree, Widget};
    use iced::keyboard::{self, key::Physical};
    crate::fonts::install();
    let renderer = crate::view::testing::renderer();
    let mut field = super::Field::new("", "abcd")
        .on_input(|s| s)
        .before(Some("before".into()))
        .after(Some(|shift| format!("after, shift {shift}")));
    let mut tree = Tree::new(&field as &dyn Widget<String, iced::Theme, iced::Renderer>);
    let bounds = Size::new(300.0, 40.0);
    let limits = iced::advanced::layout::Limits::new(Size::ZERO, bounds);
    let node = field.layout(&mut tree, &renderer, &limits);
    let state = tree.state.downcast_mut::<super::State>();
    state.focus();
    state.select_range(selected.start, selected.end);
    let (mut got, mut board) = (Vec::new(), Board::default());
    field.update(
        &mut tree,
        &iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
            location: keyboard::Location::Standard,
            modifiers,
            text: text.map(Into::into),
            repeat: false,
        }),
        iced::advanced::Layout::new(&node),
        iced::mouse::Cursor::Unavailable,
        &renderer,
        &mut board,
        &mut iced::advanced::Shell::new(&mut got),
        &iced::Rectangle::with_size(bounds),
    );
    (got.pop(), board.0)
}

fn letter(c: &str) -> iced::keyboard::Key {
    iced::keyboard::Key::Character(c.into())
}

#[test]
fn backspace_at_the_start_goes_to_what_is_before_the_field() {
    use iced::keyboard::{key::Named, Key, Modifiers};
    let back = |selected| {
        press(
            selected,
            Key::Named(Named::Backspace),
            None,
            Modifiers::empty(),
        )
        .0
    };
    assert_eq!(back(0..0).as_deref(), Some("before"));
    assert_eq!(back(0..2).as_deref(), Some("cd"));
    assert_eq!(back(1..1).as_deref(), Some("bcd"));
}

#[test]
fn delete_at_the_end_goes_to_what_is_after_the_field() {
    use iced::keyboard::{key::Named, Key, Modifiers};
    let delete = |selected, held| press(selected, Key::Named(Named::Delete), None, held).0;
    let none = Modifiers::empty();
    assert_eq!(delete(4..4, none).as_deref(), Some("after, shift false"));
    assert_eq!(
        delete(4..4, Modifiers::SHIFT).as_deref(),
        Some("after, shift true")
    );
    // Text to delete comes first.
    assert_eq!(delete(3..3, none).as_deref(), Some("abc"));
    assert_eq!(delete(2..4, none).as_deref(), Some("ab"));
    assert_ne!(
        delete(4..4, Modifiers::COMMAND).as_deref(),
        Some("after, shift false")
    );
}

#[test]
fn cut_takes_the_selection_and_nothing_without_one() {
    let cut = |selected| {
        press(
            selected,
            letter("x"),
            None,
            iced::keyboard::Modifiers::COMMAND,
        )
    };
    assert_eq!(cut(1..3), (Some("ad".into()), Some("bc".into())));
    assert_eq!(cut(2..2), (None, None));
}

#[test]
fn a_press_types_all_its_characters() {
    let typed = |text| {
        press(
            2..2,
            letter("b"),
            Some(text),
            iced::keyboard::Modifiers::empty(),
        )
        .0
    };
    assert_eq!(typed("\u{b4}b").as_deref(), Some("ab\u{b4}bcd"));
    assert_eq!(typed("\u{8}"), None, "a control character");
}
