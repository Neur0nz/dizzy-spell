//! Fault rules: which reads of which file fail, and how.
//!
//! One rule per line (or per `--rule`):
//!
//! ```text
//! <file>[@<range>] <fault> [after=<n>] [times=<n>]
//! ```
//!
//! - `<file>`: a glob (`*` any run of characters, `?` one) matched against the file's name and
//!   against its path below the mount's root, so `seg-*` and `store/seg-*` both work.
//! - `<range>`: the bytes of the file the rule covers; a read that overlaps them is hit.
//!   `A-B` is bytes A up to B (B not included), `A+N` is N bytes from A, `A-` is A to the end.
//!   Numbers take a `k`, `m` or `g` suffix (KiB, MiB, GiB) or `0x`. Without a range, the
//!   whole file.
//! - `<fault>`:
//!   - `eio`: the read fails with EIO.
//!   - `short=<n>`: the read returns at most n bytes (a short read; the caller may ask for the
//!     rest).
//!   - `eof`: the file seems to end where the range starts: the read returns the bytes before
//!     it, or none.
//!   - `stall=<ms>`: the read waits that long first, then is served.
//!   - `flip[=<byte>]`: the bytes of the read inside the range come back XORed with the byte
//!     (default 0xff).
//!   - `replace=<path>`: from this read on, the file holds the bytes of `<path>`, for handles
//!     already open too, as a file replaced on a network share is; its inode generation goes up.
//!     Fires once.
//! - `after=<n>`: the rule lets the first n reads that hit it through untouched.
//! - `times=<n>`: then it acts on at most n reads.
//!
//! `#` starts a comment; blank lines are skipped.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// What a rule does to a read it hits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    Eio,
    Short(u32),
    Eof,
    Stall(Duration),
    Flip(u8),
    Replace(PathBuf),
}

/// One fault on a file's byte range.
#[derive(Debug)]
pub struct Rule {
    pub file: String,
    /// Bytes `start..end` of the file.
    pub start: u64,
    pub end: u64,
    pub fault: Fault,
    pub after: u64,
    pub times: Option<u64>,
    /// Reads that hit the range so far.
    seen: AtomicU64,
}

impl Clone for Rule {
    fn clone(&self) -> Rule {
        Rule {
            file: self.file.clone(),
            start: self.start,
            end: self.end,
            fault: self.fault.clone(),
            after: self.after,
            times: self.times,
            seen: AtomicU64::new(self.seen.load(Ordering::Relaxed)),
        }
    }
}

impl Rule {
    /// A rule on all of `file` (a glob). It fires on every read it covers (`times`), but a
    /// `Fault::Replace` once.
    pub fn new(file: &str, fault: Fault) -> Rule {
        let times = matches!(fault, Fault::Replace(_)).then_some(1);
        Rule {
            file: file.to_string(),
            start: 0,
            end: u64::MAX,
            fault,
            after: 0,
            times,
            seen: AtomicU64::new(0),
        }
    }

    /// Only bytes `start..end`.
    pub fn range(mut self, start: u64, end: u64) -> Rule {
        self.start = start;
        self.end = end;
        self
    }

    pub fn after(mut self, n: u64) -> Rule {
        self.after = n;
        self
    }

    pub fn times(mut self, n: u64) -> Rule {
        self.times = Some(n);
        self
    }

    /// Parse one line of the syntax above; `Ok(None)` for a blank or comment line.
    pub fn parse(line: &str) -> Result<Option<Rule>, String> {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            return Ok(None);
        }
        let mut words = line.split_whitespace();
        let target = words.next().ok_or("no file")?;
        let (file, range) = match target.split_once('@') {
            Some((f, r)) => (f, Some(r)),
            None => (target, None),
        };
        if file.is_empty() {
            return Err(format!("no file in {line:?}"));
        }
        let (start, end) = match range {
            None => (0, u64::MAX),
            Some(r) => parse_range(r)?,
        };
        let fault = parse_fault(
            words
                .next()
                .ok_or_else(|| format!("no fault in {line:?}"))?,
        )?;
        let mut rule = Rule::new(file, fault).range(start, end);
        for w in words {
            match w.split_once('=') {
                Some(("after", n)) => rule.after = number(n)?,
                Some(("times", n)) => rule.times = Some(number(n)?),
                _ => return Err(format!("unknown option {w:?} in {line:?}")),
            }
        }
        Ok(Some(rule))
    }

    /// Every rule of a rules file's text.
    pub fn parse_all(text: &str) -> Result<Vec<Rule>, String> {
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            match Rule::parse(line) {
                Ok(Some(r)) => out.push(r),
                Ok(None) => {}
                Err(e) => return Err(format!("line {}: {e}", i + 1)),
            }
        }
        Ok(out)
    }

    /// Whether the rule covers this read of `rel` (the path below the mount's root).
    pub(crate) fn covers(&self, rel: &Path, off: u64, len: u64) -> bool {
        let end = off.saturating_add(len.max(1));
        off < self.end && end > self.start && self.names(rel)
    }

    fn names(&self, rel: &Path) -> bool {
        let full = rel.to_string_lossy();
        let name = rel
            .file_name()
            .map_or_else(|| full.clone(), |n| n.to_string_lossy());
        glob(self.file.as_bytes(), name.as_bytes()) || glob(self.file.as_bytes(), full.as_bytes())
    }

    /// Count a read that the rule covers; whether the rule acts on it.
    pub(crate) fn fire(&self) -> bool {
        let n = self.seen.fetch_add(1, Ordering::Relaxed);
        if n < self.after {
            return false;
        }
        self.times.is_none_or(|t| n - self.after < t)
    }

    /// Reads the rule covered so far, whether it acted or not.
    pub fn seen(&self) -> u64 {
        self.seen.load(Ordering::Relaxed)
    }
}

fn parse_fault(w: &str) -> Result<Fault, String> {
    let (name, arg) = match w.split_once('=') {
        Some((n, a)) => (n, Some(a)),
        None => (w, None),
    };
    Ok(match (name, arg) {
        ("eio", None) => Fault::Eio,
        ("eof", None) => Fault::Eof,
        ("short", Some(n)) => {
            Fault::Short(u32::try_from(number(n)?).map_err(|_| format!("short={n} too big"))?)
        }
        ("stall", Some(ms)) => Fault::Stall(Duration::from_millis(number(ms)?)),
        ("flip", None) => Fault::Flip(0xff),
        ("flip", Some(b)) => {
            Fault::Flip(u8::try_from(number(b)?).map_err(|_| format!("flip={b} is not a byte"))?)
        }
        ("replace", Some(p)) if !p.is_empty() => Fault::Replace(PathBuf::from(p)),
        _ => return Err(format!("unknown fault {w:?}")),
    })
}

fn parse_range(r: &str) -> Result<(u64, u64), String> {
    if let Some((a, n)) = r.split_once('+') {
        let a = number(a)?;
        return Ok((a, a.saturating_add(number(n)?)));
    }
    match r.split_once('-') {
        Some((a, "")) => Ok((number(a)?, u64::MAX)),
        Some((a, b)) => {
            let (a, b) = (number(a)?, number(b)?);
            if b <= a {
                return Err(format!("empty range {r:?}"));
            }
            Ok((a, b))
        }
        None => Err(format!("range {r:?} is not A-B, A+N or A-")),
    }
}

/// A count of bytes or items: decimal or 0x hex, with an optional k, m or g (binary) suffix.
pub fn number(s: &str) -> Result<u64, String> {
    let bad = || format!("not a number: {s:?}");
    if let Some(h) = s.strip_prefix("0x") {
        return u64::from_str_radix(h, 16).map_err(|_| bad());
    }
    let (digits, shift) = match s.as_bytes().last() {
        Some(b'k' | b'K') => (&s[..s.len() - 1], 10),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 20),
        Some(b'g' | b'G') => (&s[..s.len() - 1], 30),
        _ => (s, 0),
    };
    let n: u64 = digits.parse().map_err(|_| bad())?;
    n.checked_mul(1 << shift).ok_or_else(bad)
}

/// `*` and `?` glob match over bytes.
fn glob(pat: &[u8], s: &[u8]) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == s[i]) {
            p += 1;
            i += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star = Some((p, i));
            p += 1;
        } else if let Some((sp, si)) = star {
            p = sp + 1;
            i = si + 1;
            star = Some((sp, si + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_form() {
        let r = Rule::parse("seg-*@8k+4k eio after=2 times=1")
            .unwrap()
            .unwrap();
        assert_eq!((r.start, r.end), (8192, 12288));
        assert_eq!(r.fault, Fault::Eio);
        assert_eq!((r.after, r.times), (2, Some(1)));
        let r = Rule::parse("tiny@4096- flip=0x5a").unwrap().unwrap();
        assert_eq!(
            (r.start, r.end, r.fault),
            (4096, u64::MAX, Fault::Flip(0x5a))
        );
        let r = Rule::parse("names@0-1m stall=250 # slow").unwrap().unwrap();
        assert_eq!(r.fault, Fault::Stall(Duration::from_millis(250)));
        assert_eq!(r.end, 1 << 20);
        assert_eq!(
            Rule::parse("x short=100").unwrap().unwrap().fault,
            Fault::Short(100)
        );
        assert_eq!(Rule::parse("x eof").unwrap().unwrap().fault, Fault::Eof);
        let r = Rule::parse("x replace=/tmp/y").unwrap().unwrap();
        assert_eq!(r.times, Some(1), "a replace fires once");
        let built = Rule::new("x", Fault::Replace("/tmp/y".into()));
        assert_eq!(built.times, r.times, "however it was made");
        let r = Rule::parse("x replace=/tmp/y times=3").unwrap().unwrap();
        assert_eq!(r.times, Some(3));
        assert!(Rule::parse("  # only a comment").unwrap().is_none());
        for bad in [
            "x",
            "x@5-2 eio",
            "x nope",
            "x eio when=3",
            "x short",
            "x flip=300",
        ] {
            assert!(Rule::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn covers_overlapping_reads_of_matching_files() {
        let r = Rule::parse("seg-*@4096+4096 eio").unwrap().unwrap();
        let p = Path::new("store/seg-0001");
        assert!(r.covers(p, 0, 4097));
        assert!(r.covers(p, 8191, 1));
        assert!(!r.covers(p, 0, 4096));
        assert!(!r.covers(p, 8192, 4096));
        assert!(!r.covers(Path::new("store/names"), 4096, 4096));
        let r = Rule::parse("store/n?mes eio").unwrap().unwrap();
        assert!(r.covers(Path::new("store/names"), 0, 1));
    }

    #[test]
    fn after_and_times_count_hits() {
        let r = Rule::parse("x eio after=1 times=2").unwrap().unwrap();
        let fired: Vec<bool> = (0..5).map(|_| r.fire()).collect();
        assert_eq!(fired, [false, true, true, false, false]);
        assert_eq!(r.seen(), 5);
    }

    #[test]
    fn globs() {
        assert!(glob(b"*", b"anything"));
        assert!(glob(b"a*c", b"abbbc"));
        assert!(glob(b"a*b*c", b"axxbyyc"));
        assert!(!glob(b"a*c", b"abd"));
        assert!(glob(b"?x", b"ax"));
        assert!(!glob(b"?x", b"x"));
    }
}
