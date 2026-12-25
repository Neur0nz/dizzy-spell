//! The query as graphemes: a fork of iced_widget 0.14.2's `text_input::Value` (MIT, by Héctor
//! Ramón and the iced contributors), with the word segments the field's visual word jumps need
//! and removal of a set of graphemes that need not be contiguous.

use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Value {
    graphemes: Vec<String>,
}

impl Value {
    pub fn new(string: &str) -> Self {
        Value {
            graphemes: string.graphemes(true).map(String::from).collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.graphemes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.graphemes.is_empty()
    }

    /// Where the word at or before `index` starts, past any spaces before `index`.
    pub fn previous_start_of_word(&self, index: usize) -> usize {
        let index = index.min(self.len());
        let previous = self.graphemes[..index].concat();
        previous
            .split_word_bound_indices()
            .rfind(|(_, word)| !word.trim_start().is_empty())
            .map(|(i, word)| {
                index
                    - word.graphemes(true).count()
                    - previous[i + word.len()..].graphemes(true).count()
            })
            .unwrap_or(0)
    }

    /// Where the word at or after `index` ends, past any spaces after `index`.
    pub fn next_end_of_word(&self, index: usize) -> usize {
        let index = index.min(self.len());
        let next = self.graphemes[index..].concat();
        next.split_word_bound_indices()
            .find(|(_, word)| !word.trim_start().is_empty())
            .map(|(i, word)| {
                index + word.graphemes(true).count() + next[..i].graphemes(true).count()
            })
            .unwrap_or(self.len())
    }

    /// For each grapheme, the number of its word segment (Unicode word boundaries) and whether
    /// that segment is white space.
    pub fn words(&self) -> Vec<(usize, bool)> {
        let text = self.to_string();
        let mut out = Vec::with_capacity(self.len());
        for (n, word) in text.split_word_bounds().enumerate() {
            let space = word.trim_start().is_empty();
            out.extend(std::iter::repeat_n(
                (n, space),
                word.graphemes(true).count(),
            ));
        }
        out.resize(self.len(), (usize::MAX, false));
        out
    }

    /// The grapheme that byte `at` of the value's string falls in (the value's length past
    /// its end).
    pub fn index_of_byte(&self, at: usize) -> usize {
        let mut end = 0;
        for (i, g) in self.graphemes.iter().enumerate() {
            end += g.len();
            if at < end {
                return i;
            }
        }
        self.len()
    }

    /// The graphemes at `indices`, in the order given, as one string.
    pub fn pick(&self, indices: &[usize]) -> String {
        indices
            .iter()
            .filter_map(|&i| self.graphemes.get(i).map(String::as_str))
            .collect()
    }

    /// Puts `text` before grapheme `index`. Returns how many graphemes the value grew by,
    /// which is less than `text` holds when a mark joins the grapheme before it.
    pub fn insert(&mut self, index: usize, text: &str) -> usize {
        let before = self.len();
        let index = index.min(before);
        let joined = format!(
            "{}{}{}",
            self.graphemes[..index].concat(),
            text,
            self.graphemes[index..].concat()
        );
        *self = Value::new(&joined);
        self.len().saturating_sub(before)
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.len() {
            self.graphemes.remove(index);
        }
    }

    /// Removes the graphemes at `indices` (any order, contiguous or not).
    pub fn remove_set(&mut self, indices: &[usize]) {
        let mut sorted = indices.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        for &i in sorted.iter().rev() {
            self.remove(i);
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.graphemes.concat())
    }
}

#[cfg(test)]
mod tests {
    use super::Value;

    #[test]
    fn words_match_iced_s_word_bounds() {
        let v = Value::new("foo-bar  baz");
        assert_eq!(v.next_end_of_word(0), 3);
        assert_eq!(v.next_end_of_word(3), 4);
        assert_eq!(v.next_end_of_word(7), 12);
        assert_eq!(v.previous_start_of_word(12), 9);
        assert_eq!(v.previous_start_of_word(9), 4);
        let w = v.words();
        assert_eq!(w.len(), 12);
        assert!(w[7].1 && w[8].1 && !w[9].1);
        assert_eq!(w[0].0, w[2].0);
        assert_ne!(w[2].0, w[3].0);
    }

    #[test]
    fn a_byte_falls_in_its_grapheme() {
        let v = Value::new("ab\u{e9}e\u{301}x");
        let at: Vec<usize> = (0..=8).map(|b| v.index_of_byte(b)).collect();
        assert_eq!(at, [0, 1, 2, 2, 3, 3, 3, 4, 5]);
    }

    #[test]
    fn a_set_comes_out_whatever_its_order() {
        let mut v = Value::new("abcdef");
        v.remove_set(&[4, 1, 2]);
        assert_eq!(v.to_string(), "adf");
        assert_eq!(Value::new("abc").pick(&[0, 2]), "ac");
    }

    #[test]
    fn a_mark_joins_the_letter_before_it() {
        let mut v = Value::new("ab");
        assert_eq!(v.insert(1, "\u{301}"), 0);
        assert_eq!(v.len(), 2);
        assert_eq!(v.insert(2, "cd"), 2);
    }
}
