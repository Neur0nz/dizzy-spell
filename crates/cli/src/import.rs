//! `dizzy import`: start the usage history from what other tools kept. Only when asked: the
//! window never reads these on its own.
//!
//! Imported entries count as history from elsewhere: they rank like uses, but are not counted
//! as uses or as picks for any text. Only paths that exist now are kept.

use crate::args::{words, Stop};
use crate::usage::history;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
  dizzy import zoxide [-]   zoxide's folders and scores (`zoxide query --list --score`,
                            or those lines on standard input with -)
  dizzy import recent       the system's recent files: recently-used.xbel on Linux, the
                            Recent folder's shortcuts on Windows";

pub fn run(args: &[OsString]) -> Result<ExitCode, Stop> {
    let words: Vec<_> = words(args, HELP)?.iter().map(|w| w.to_str()).collect();
    let found = match words[..] {
        [Some("zoxide")] => from_zoxide(&zoxide_output()?, oskit::now()),
        [Some("zoxide"), Some("-")] => {
            let mut t = String::new();
            let read = std::io::stdin().read_to_string(&mut t);
            read.map_err(|e| e.to_string())?;
            from_zoxide(&t, oskit::now())
        }
        [Some("recent")] => recent()?,
        _ => return Err(Stop::Refuse(format!("import what?\n{HELP}"))),
    };
    let total = found.len();
    let kept: Vec<_> = found.into_iter().filter(|u| u.0.exists()).collect();
    let e = history()?;
    e.import_uses(&kept);
    if let Some(err) = e.history_error() {
        return Err(err.into());
    }
    println!(
        "imported {} entries ({} more no longer exist)",
        kept.len(),
        total - kept.len()
    );
    Ok(ExitCode::SUCCESS)
}

fn zoxide_output() -> Result<String, String> {
    let out = std::process::Command::new("zoxide")
        .args(["query", "--list", "--score"])
        .output()
        .map_err(|e| format!("could not run zoxide: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "zoxide failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// zoxide's `score path` lines as history: each folder used now, weighing the log of its
/// score (zoxide adds one per visit and ages them), so that a long habit counts for a few
/// opens and not for hundreds.
pub fn from_zoxide(text: &str, now: i64) -> Vec<(PathBuf, i64, f32)> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (score, path) = l.split_once(char::is_whitespace)?;
            let score: f32 = score.parse().ok()?;
            let path = path.trim_start();
            (!path.is_empty() && score > 0.0).then(|| {
                let w = score.ln_1p().min(6.0);
                (PathBuf::from(path), now, w)
            })
        })
        .collect()
}

fn recent() -> Result<Vec<(PathBuf, i64, f32)>, String> {
    if cfg!(windows) {
        let dir = std::env::var_os("APPDATA")
            .map(|a| PathBuf::from(a).join(r"Microsoft\Windows\Recent"))
            .ok_or("APPDATA is not set")?;
        return Ok(from_recent_folder(&dir));
    }
    let base = oskit::dirs::data().ok_or("no home folder")?;
    let file = base.join("recently-used.xbel");
    let text = std::fs::read_to_string(&file)
        .map_err(|e| format!("could not read {}: {e}", file.display()))?;
    Ok(from_xbel(&text))
}

/// Windows' Recent folder: a shortcut per file or folder opened, changed when it is opened
/// again. Each counts half an open, at its shortcut's time.
fn from_recent_folder(dir: &Path) -> Vec<(PathBuf, i64, f32)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
        })
        .filter_map(|e| {
            let at = e
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs() as i64;
            let target = lnk_target(&std::fs::read(e.path()).ok()?)?;
            Some((PathBuf::from(target), at, 0.5))
        })
        .collect()
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// A NUL-terminated string in the system code page; read as Latin-1, so a name outside
/// ASCII may come out wrong (and then not exist, and be dropped).
fn ansi_at(b: &[u8], at: usize) -> Option<String> {
    let s = b.get(at..)?;
    let end = s.iter().position(|&c| c == 0)?;
    Some(s[..end].iter().map(|&c| c as char).collect())
}

fn utf16_at(b: &[u8], at: usize) -> Option<String> {
    let mut units = Vec::new();
    let mut i = at;
    loop {
        let u = u16_at(b, i)? as u16;
        if u == 0 {
            break;
        }
        units.push(u);
        i += 2;
    }
    String::from_utf16(&units).ok()
}

/// The target of a shell link (MS-SHLLINK): its LinkInfo's local base path, or network share
/// name, and common path suffix.
pub fn lnk_target(b: &[u8]) -> Option<String> {
    const HAS_ID_LIST: usize = 0x1;
    const HAS_LINK_INFO: usize = 0x2;
    if u32_at(b, 0)? != 0x4C {
        return None;
    }
    let flags = u32_at(b, 0x14)?;
    let mut at = 0x4C;
    if flags & HAS_ID_LIST != 0 {
        at += 2 + u16_at(b, at)?;
    }
    if flags & HAS_LINK_INFO == 0 {
        return None;
    }
    let info = b.get(at..at + u32_at(b, at)?)?;
    let header = u32_at(info, 4)?;
    let info_flags = u32_at(info, 8)?;
    let unicode = header >= 0x24;
    let suffix = if unicode && u32_at(info, 0x20)? != 0 {
        utf16_at(info, u32_at(info, 0x20)?)?
    } else {
        ansi_at(info, u32_at(info, 0x18)?)?
    };
    let base = if info_flags & 0x1 != 0 {
        if unicode && u32_at(info, 0x1C)? != 0 {
            utf16_at(info, u32_at(info, 0x1C)?)?
        } else {
            ansi_at(info, u32_at(info, 0x10)?)?
        }
    } else if info_flags & 0x2 != 0 {
        let net = u32_at(info, 0x14)?;
        let link = info.get(net..)?;
        let name_at = u32_at(link, 8)?;
        let name = if name_at > 0x14 {
            utf16_at(link, u32_at(link, 0x14)?)?
        } else {
            ansi_at(link, name_at)?
        };
        if suffix.is_empty() {
            name
        } else {
            format!("{name}\\")
        }
    } else {
        return None;
    };
    let path = base + &suffix;
    (!path.is_empty()).then_some(path)
}

/// The freedesktop recently-used list: each bookmark's file, at its modified time, counting
/// half an open for each time an application says it was used (at most ten).
pub fn from_xbel(text: &str) -> Vec<(PathBuf, i64, f32)> {
    let mut out = Vec::new();
    for part in text.split("<bookmark ").skip(1) {
        let end = part.find("</bookmark>").unwrap_or(part.len());
        let body = &part[..end];
        let Some(href) = attr(body, "href") else {
            continue;
        };
        let Some(path) = href.strip_prefix("file://").map(percent_decode) else {
            continue;
        };
        let at = attr(body, "modified")
            .or_else(|| attr(body, "visited"))
            .or_else(|| attr(body, "added"))
            .and_then(|t| iso_seconds(&t));
        let Some(at) = at else {
            continue;
        };
        let count: f32 = body
            .split("count=\"")
            .skip(1)
            .filter_map(|c| c.split('"').next()?.parse::<f32>().ok())
            .sum();
        let w = 0.5 * count.clamp(1.0, 10.0);
        out.push((PathBuf::from(path), at, w));
    }
    out
}

/// The first attribute `name` in `body`, which starts just after an element's name.
fn attr(body: &str, name: &str) -> Option<String> {
    let lead = format!("{name}=\"");
    let start = if body.starts_with(&lead) {
        lead.len()
    } else {
        body.find(&format!(" {lead}"))? + lead.len() + 1
    };
    let len = body[start..].find('"')?;
    Some(unescape_xml(&body[start..start + len]))
}

fn unescape_xml(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// A URI's path with its `%HH` escapes decoded; a `%` not followed by two hex digits stays.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |i: usize| b.get(i).and_then(|&c| (c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let (Some(hi), Some(lo)) = (hex(i + 1), hex(i + 2)) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Seconds since 1970 of an ISO 8601 UTC time ("2024-03-01T10:00:00.123Z").
fn iso_seconds(t: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3_600 + mi * 60 + s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_escapes_decode_and_anything_else_stays() {
        assert_eq!(percent_decode("/a%20b/%C3%A9t%c3%a9"), "/a b/été");
        // Not two hex digits after it: the `%` is kept as it is, whatever follows.
        for s in ["/%é", "/%aé", "/50%", "/5%2", "/%+1", "/%zz", "%"] {
            assert_eq!(percent_decode(s), s, "{s:?}");
        }
    }

    #[test]
    fn zoxide_lines_weigh_the_log_of_their_score() {
        let got = from_zoxide("  12.5 /home/d/projects\n   0.3 /tmp/x y\nbad\n", 100);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, PathBuf::from("/home/d/projects"));
        assert!((got[0].2 - 12.5f32.ln_1p()).abs() < 1e-6);
        assert_eq!(got[1].0, PathBuf::from("/tmp/x y"));
        assert_eq!(got[1].1, 100);
    }

    #[test]
    fn xbel_bookmarks_give_their_file_time_and_count() {
        let x = r#"<?xml version="1.0"?>
<xbel version="1.0">
  <bookmark href="file:///home/d/My%20Notes/a&amp;b.txt" added="2024-03-01T10:00:00Z" modified="2024-03-02T11:30:15.123456Z" visited="2024-03-01T10:00:00Z">
    <info><metadata owner="http://freedesktop.org">
      <bookmark:applications>
        <bookmark:application name="gedit" exec="&apos;gedit %u&apos;" modified="2024-03-02T11:30:15Z" count="3"/>
        <bookmark:application name="vim" exec="vim" modified="2024-03-01T10:00:00Z" count="2"/>
      </bookmark:applications>
    </metadata></info>
  </bookmark>
  <bookmark href="https://example.com/x" modified="2024-03-02T11:30:15Z"></bookmark>
</xbel>"#;
        let got = from_xbel(x);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, PathBuf::from("/home/d/My Notes/a&b.txt"));
        assert_eq!(got[0].1, 1_709_379_015);
        assert_eq!(got[0].2, 2.5);
    }

    #[test]
    fn iso_times_are_unix_seconds() {
        assert_eq!(iso_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_seconds("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(iso_seconds("2024-12-31T23:59:59Z"), Some(1_735_689_599));
    }

    /// A shell link with an ID list to skip and a LinkInfo naming `base` + `suffix`.
    fn lnk(base: &str, suffix: &str, unicode: bool) -> Vec<u8> {
        let mut b = vec![0u8; 0x4C];
        b[0] = 0x4C;
        b[0x14] = 0x1 | 0x2;
        // An ID list of 6 bytes.
        b.extend_from_slice(&6u16.to_le_bytes());
        b.extend_from_slice(&[9; 6]);
        let header: u32 = if unicode { 0x24 } else { 0x1C };
        let mut info = vec![0u8; header as usize];
        let base_at = info.len();
        info.extend_from_slice(base.as_bytes());
        info.push(0);
        let suffix_at = info.len();
        info.extend_from_slice(suffix.as_bytes());
        info.push(0);
        let (mut ubase_at, mut usuffix_at) = (0, 0);
        if unicode {
            ubase_at = info.len();
            for u in base.encode_utf16().chain([0]) {
                info.extend_from_slice(&u.to_le_bytes());
            }
            usuffix_at = info.len();
            for u in suffix.encode_utf16().chain([0]) {
                info.extend_from_slice(&u.to_le_bytes());
            }
        }
        let size = info.len() as u32;
        let put = |info: &mut Vec<u8>, at: usize, v: u32| {
            info[at..at + 4].copy_from_slice(&v.to_le_bytes())
        };
        put(&mut info, 0, size);
        put(&mut info, 4, header);
        put(&mut info, 8, 1);
        put(&mut info, 0x10, base_at as u32);
        put(&mut info, 0x18, suffix_at as u32);
        if unicode {
            put(&mut info, 0x1C, ubase_at as u32);
            put(&mut info, 0x20, usuffix_at as u32);
        }
        b.extend_from_slice(&info);
        b
    }

    #[test]
    fn shell_links_name_their_target() {
        assert_eq!(
            lnk_target(&lnk(r"C:\Users\d\report.docx", "", false)).as_deref(),
            Some(r"C:\Users\d\report.docx")
        );
        assert_eq!(
            lnk_target(&lnk(r"C:\Users\d\", "Résumé.pdf", true)).as_deref(),
            Some(r"C:\Users\d\Résumé.pdf")
        );
        assert_eq!(lnk_target(b"not a link"), None);
        assert_eq!(lnk_target(&lnk("x", "", false)[..0x50]), None);
    }
}
