//! Soft keyboard text for GameActivity (dizzy-spell patch, see `vendor/README.md`).
//!
//! GameActivity does not send typed text as key events: the keyboard edits a text buffer that
//! the activity keeps (GameTextInput), and each change arrives as the whole buffer and a
//! composing region. Upstream winit 0.30 drops those events, so nothing but hardware keys
//! reached the app. This turns each new buffer into what winit's other platforms send: what
//! was taken back as Backspace presses, what was added as [`Ime::Commit`], and the word being
//! composed as [`Ime::Preedit`].
//!
//! The buffer is compared with the one before, so the app's field and the keyboard agree as
//! long as editing happens at the end of the text, which is how a search line is typed. The
//! keyboard's word being composed is taken to end the buffer; text after it is ignored until
//! the keyboard commits. A Backspace takes back one grapheme (as text fields do, and the
//! dizzy-spell query field does), so the text taken back starts on one.
//!
//! The module needs nothing from Android: `crates/ui` (`field::soft_keyboard`) compiles it
//! into its tests, which is where these run.
//!
//! [`Ime::Commit`]: crate::event::Ime::Commit
//! [`Ime::Preedit`]: crate::event::Ime::Preedit

use std::sync::Mutex;

use unicode_segmentation::UnicodeSegmentation;

/// What the keyboard did since the last buffer.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Edit {
    /// How many graphemes to take back, as Backspace presses.
    pub backspaces: usize,
    /// Text to add after that.
    pub commit: String,
    /// The word being composed: `Some("")` clears a shown one, `None` leaves it as it is.
    pub preedit: Option<String>,
}

/// The committed text the app has been sent so far, and whether a word is shown as composing.
#[derive(Debug, Default)]
pub(crate) struct Mirror {
    committed: String,
    composing: bool,
    /// Whether [`crate::event::Ime::Enabled`] went out since the keyboard was last emptied.
    pub opened: bool,
}

/// One per process: Android runs one activity window, and both the event loop (which reads
/// the keyboard's buffers) and the calls that empty the buffer reach it. All of them run on
/// the event loop's thread.
pub(crate) static MIRROR: Mutex<Mirror> = Mutex::new(Mirror {
    committed: String::new(),
    composing: false,
    opened: false,
});

impl Mirror {
    /// Forget the old buffer: the keyboard starts again from an empty one.
    pub fn reset(&mut self) {
        *self = Mirror::default();
    }

    /// The edit that turns what the app has into the keyboard's `text`, whose composing region
    /// is `compose` in Java's UTF-16 units.
    pub fn update(&mut self, text: &str, compose: Option<(usize, usize)>) -> Edit {
        let (committed, preedit) = match compose {
            Some((start, end)) if start != end => {
                let lo = byte_at(text, start.min(end));
                let hi = byte_at(text, start.max(end));
                (&text[..lo], Some(&text[lo..hi]))
            }
            _ => (text, None),
        };
        let same = shared_graphemes(&self.committed, committed);
        let edit = Edit {
            backspaces: self.committed[same..].graphemes(true).count(),
            commit: committed[same..].to_owned(),
            preedit: match preedit {
                Some(word) => Some(word.to_owned()),
                None if self.composing => Some(String::new()),
                None => None,
            },
        };
        self.committed = committed.to_owned();
        self.composing = preedit.is_some_and(|word| !word.is_empty());
        edit
    }
}

/// The byte offset of a position counted in UTF-16 units, as Java's text offsets are. Past the
/// end means the end, and inside a surrogate pair means the character's start.
fn byte_at(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (byte, c) in text.char_indices() {
        if units + c.len_utf16() > utf16 {
            return byte;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// The length in bytes of the graphemes `old` and `new` begin with alike: whole graphemes of
/// both, so that taking back the rest of `old` grapheme by grapheme leaves exactly that.
fn shared_graphemes(old: &str, new: &str) -> usize {
    let mut a = old.grapheme_indices(true);
    let mut b = new.grapheme_indices(true);
    let mut same = 0;
    loop {
        match (a.next(), b.next()) {
            (Some((i, x)), Some((_, y))) if x == y => same = i + x.len(),
            _ => return same,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A search line as the query field edits it: graphemes, Backspace takes back the last,
    /// and committed text is joined on and split into graphemes again.
    #[derive(Default)]
    struct Line(String);

    impl Line {
        fn apply(&mut self, edit: &Edit) {
            let mut graphemes: Vec<&str> = self.0.graphemes(true).collect();
            graphemes.truncate(graphemes.len().saturating_sub(edit.backspaces));
            self.0 = graphemes.concat() + &edit.commit;
        }
    }

    /// The keyboard's buffer `text` with the word in `compose` (UTF-16 units) being composed.
    fn typed(m: &mut Mirror, line: &mut Line, text: &str, compose: Option<(usize, usize)>) -> Edit {
        let edit = m.update(text, compose);
        line.apply(&edit);
        edit
    }

    fn edit(backspaces: usize, commit: &str, preedit: Option<&str>) -> Edit {
        Edit {
            backspaces,
            commit: commit.to_owned(),
            preedit: preedit.map(str::to_owned),
        }
    }

    #[test]
    fn composing_a_word_shows_it_and_the_space_commits_it() {
        let (mut m, mut line) = (Mirror::default(), Line::default());
        assert_eq!(
            typed(&mut m, &mut line, "he", Some((0, 2))),
            edit(0, "", Some("he"))
        );
        assert_eq!(
            typed(&mut m, &mut line, "hel", Some((0, 3))),
            edit(0, "", Some("hel"))
        );
        assert_eq!(
            typed(&mut m, &mut line, "hello ", None),
            edit(0, "hello ", Some(""))
        );
        assert_eq!(
            typed(&mut m, &mut line, "hello w", Some((6, 7))),
            edit(0, "", Some("w"))
        );
        assert_eq!(line.0, "hello ");
    }

    #[test]
    fn hebrew_and_surrogate_pairs_count_java_units() {
        let (mut m, mut line) = (Mirror::default(), Line::default());
        assert_eq!(
            typed(&mut m, &mut line, "שלום", None),
            edit(0, "שלום", None)
        );
        // "😀" is two UTF-16 units: the compose region after it starts at 6.
        assert_eq!(
            typed(&mut m, &mut line, "שלום😀ab", Some((6, 8))),
            edit(0, "😀", Some("ab"))
        );
        assert_eq!(line.0, "שלום😀");
    }

    #[test]
    fn deleting_takes_back_one_grapheme_per_backspace() {
        let (mut m, mut line) = (Mirror::default(), Line::default());
        typed(&mut m, &mut line, "קובץ", None);
        assert_eq!(typed(&mut m, &mut line, "קו", None), edit(2, "", None));
        assert_eq!(line.0, "קו");
    }

    #[test]
    fn an_emoji_with_a_skin_tone_is_one_backspace() {
        let (mut m, mut line) = (Mirror::default(), Line::default());
        typed(&mut m, &mut line, "a👍🏽", None);
        assert_eq!(typed(&mut m, &mut line, "a", None), edit(1, "", None));
        assert_eq!(line.0, "a");
    }

    #[test]
    fn a_mark_taken_off_a_letter_takes_the_letter_back_and_writes_it_again() {
        // Hebrew with niqqud, then Hindi: the mark and its letter are one grapheme.
        for (before, after) in [("שָׁלוֹם", "שָׁלו"), ("कि", "क")] {
            let (mut m, mut line) = (Mirror::default(), Line::default());
            typed(&mut m, &mut line, before, None);
            typed(&mut m, &mut line, after, None);
            assert_eq!(line.0, after, "from {before}");
        }
    }

    #[test]
    fn a_correction_takes_back_the_word_and_composes_it_again() {
        let (mut m, mut line) = (Mirror::default(), Line::default());
        typed(&mut m, &mut line, "किताब helo ", None);
        // The keyboard marks "helo" to replace it: the text after it is not sent yet.
        assert_eq!(
            typed(&mut m, &mut line, "किताब helo ", Some((6, 10))),
            edit(5, "", Some("helo"))
        );
        assert_eq!(line.0, "किताब ");
        assert_eq!(
            typed(&mut m, &mut line, "किताब hello ", None),
            edit(0, "hello ", Some(""))
        );
        assert_eq!(line.0, "किताब hello ");
    }

    #[test]
    fn a_reset_starts_from_an_empty_buffer() {
        let mut m = Mirror::default();
        m.update("abc", None);
        m.reset();
        assert_eq!(m.update("d", None), edit(0, "d", None));
    }
}
