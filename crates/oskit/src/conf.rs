//! Settings files people can read and change: one `key = value` a line, with comments after `#`.

use std::io;

/// The settings in `text`, each with the number of its line; `None` for a line that is no
/// `key = value`. Empty lines and comments are left out, and so is the mark that some editors
/// begin a file with.
pub fn pairs(text: &str) -> impl Iterator<Item = (usize, Option<(&str, &str)>)> {
    let text = text.trim_start_matches('\u{feff}');
    let lines = text.lines().map(str::trim).enumerate();
    lines
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
        .map(|(n, l)| {
            let pair = l.split_once('=').map(|(k, v)| (k.trim(), v.trim()));
            (n + 1, pair)
        })
}

/// Give `take` each setting in `text`. The first it refuses, or a line that is none, is an
/// error that names the line. So is text with no setting at all: that is what a write cut
/// short leaves, not settings with nothing in them.
pub fn read(text: &str, mut take: impl FnMut(&str, &str) -> Result<(), String>) -> io::Result<()> {
    let mut found = false;
    for (n, pair) in pairs(text) {
        let (k, v) = pair.ok_or_else(|| invalid(format!("line {n}: expected `key = value`")))?;
        take(k, v).map_err(|why| invalid(format!("line {n}: {why}")))?;
        found = true;
    }
    match found {
        true => Ok(()),
        false => Err(invalid("it holds no settings".into())),
    }
}

fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_read_a_line_at_a_time() {
        let mut got = Vec::new();
        let text = "\u{feff}# made by hand\r\n\r\n  a = 1 \r\nb=x = y\nc =\n";
        read(text, |k, v| {
            got.push(format!("{k}:{v}"));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, ["a:1", "b:x = y", "c:"]);
    }

    #[test]
    fn what_cannot_be_read_is_told_with_its_line() {
        let no = |text: &str| {
            let one = |k: &str, _: &str| match k {
                "a" => Ok(()),
                _ => Err("not a".to_string()),
            };
            read(text, one).unwrap_err().to_string()
        };
        assert_eq!(no("a = 1\n\nb = 2"), "line 3: not a");
        assert_eq!(no("# x\na"), "line 2: expected `key = value`");
        assert_eq!(no("# x\n\n"), "it holds no settings");
        assert_eq!(no(""), "it holds no settings");
    }
}
