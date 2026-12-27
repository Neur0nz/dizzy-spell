//! The line that lists the pages of the system's settings in place of files (`settings:sound`),
//! beside `procs`, whose `ps:` is read alike.

use engine::layout::Pair;
pub use engine::pages::offered;

use crate::procs;

/// The word before the colon.
pub const NAME: &str = "settings";

/// A query line that lists pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask<'a> {
    /// What the pages are searched for, empty for all.
    pub words: &'a str,
    /// Where the name starts in the line, and where its colon ends.
    pub name: (usize, usize),
}

/// Whether `line` lists pages: it begins with the name and a colon.
pub fn ask(line: &str) -> Option<Ask<'_>> {
    let start = line.len() - line.trim_start().len();
    let (name, words) = line[start..].split_once(':')?;
    name.eq_ignore_ascii_case(NAME).then(|| Ask {
        words: words.trim(),
        name: (start, start + name.len() + 1),
    })
}

/// The words of `ask`, as typed and, where they are others, on the other keyboard layout of
/// `pair`.
pub fn readings(ask: Ask<'_>, pair: Option<&Pair>) -> Vec<Vec<String>> {
    let split = |s: &str| -> Vec<String> {
        let words = s.split_whitespace().map(|w| w.replace('"', ""));
        words.filter(|w| !w.is_empty()).collect()
    };
    let mut all = vec![split(ask.words)];
    let other = pair.map(|p| split(&p.to_latin(ask.words)));
    all.extend(other.filter(|o| *o != all[0]));
    all
}

/// Rewrite the name at the start of `line` as `ask` reads it (`procs::read_name`).
pub fn read_name(line: &mut String, pair: Option<&Pair>) {
    procs::read_own_name(line, pair, &[NAME]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_begins_with_the_name_lists_pages() {
        let words = |line| ask(line).map(|a| a.words);
        assert_eq!(words("settings:"), Some(""));
        assert_eq!(words(" Settings: dark mode "), Some("dark mode"));
        assert_eq!(ask(" settings:a").unwrap().name, (1, 10));
        for line in [
            "settings",
            "my settings:",
            "\"settings:\"",
            "setting:",
            ":settings",
        ] {
            assert_eq!(ask(line), None, "{line}");
        }
    }

    #[test]
    fn it_is_read_on_the_other_keyboard_layout_too() {
        use engine::layout::tables;
        let pair = Pair::new(tables::us(), tables::hebrew());
        let mut line = "דקאאןמעד:דםומג".to_string();
        read_name(&mut line, Some(&pair));
        assert_eq!(line, "settings:דםומג");
        let all = readings(ask(&line).unwrap(), Some(&pair));
        assert_eq!(all, [["דםומג"], ["sound"]]);
        assert_eq!(readings(ask("settings:").unwrap(), Some(&pair)), [[""; 0]]);
    }
}
