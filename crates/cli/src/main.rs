//! `dizzy`: search file names from the command line.
//!
//! `dizzy <query...>` searches; `dizzy` alone is the search as you type (`tui`); `HELP` lists its options and the other commands.
//!
//! The query language is the window's: words ANDed, `!word`, `ext:`, `*.rs`, `file:`,
//! `folder:`, `size:`, `dm:`, `in:`, and on the attributes the index keeps `dc:`, `da:`,
//! `owner:`, `attrib:`. It answers from the index the window saved for the same
//! roots, without taking it from the window; with no saved index, or with `--walk`, it walks the
//! roots first.
//!
//! Long rows give the size (`<dir>` for a folder) and the modified time in Unix seconds, then
//! each optional attribute the index keeps, in this order: created and accessed time (Unix
//! seconds, `-` where unknown), the owner's name (or user ID), and the flags as `hrs`
//! (hidden, read-only, system; `-` for each one not set). An index that keeps none prints
//! size, modified and path only.

mod args;
mod import;
mod jump;
mod profile;
mod tui;
mod usage;

use appcore::search::Order;
use args::{plain, write_path, Stop};
use engine::{AttrSet, Count, Engine, Flags, Row, SettingsProblem, Sort, SortBy, Status};
use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

const HELP: &str = "\
dizzy: search file names

  dizzy                        search as you type, in the terminal
  dizzy [options] <query...>   the matches, a path a line
  dizzy z <keywords...>        the folder to jump to
  dizzy init <shell>           the shell code for the jump command, dz
  dizzy init --install         put it in the shells' startup files
  dizzy usage                  what you opened, and what the first view suggests
  dizzy add <path>             record a jump into a folder
  dizzy import zoxide|recent   take over history from other programs
Each of these says more with --help. To search for a word that is a command, or that
starts with -, put -- before it: dizzy -- import

Options:
  -r, --root <path>   search this folder (repeatable; default: the folders the window indexes)
  -n <count>          print at most this many rows (default 100; 0 for all)
  -s, --sort <key>    name, path, size, modified, created, accessed, owner, type, ext or
                      marks: hidden, read-only and system (default name)
      --desc          reverse the order
  -l                  long rows: size, modified, the kept attributes, path
  -i, --interactive   search as you type, starting with the query
  -c, --count         print only the number of matches
  -0, --print0        end each row with a zero byte instead of a new line, for xargs -0
      --walk          read the folders now instead of the saved index
  -h, --help          this help
  -V, --version       the version

The query is written as in the window: words, \"a phrase\", !word, ext:pdf, *.rs, file:,
folder:, size:>10mb, dm:today, in:docs. Quote what your shell would take for itself.
In the terminal Enter opens; where the output is taken, as in vim \"$(dizzy)\", it prints the path.
It answers from the index the window saved. What changed in the last moments, or under the
smallest memory layout since the window last wrote its file, is not in it.";

/// Rows printed when no `-n` says how many.
const ROWS: usize = 100;

#[derive(Debug, Default, PartialEq)]
struct Args {
    roots: Vec<PathBuf>,
    limit: Option<usize>,
    sort: Option<SortBy>,
    desc: bool,
    interactive: bool,
    long: bool,
    count: bool,
    zero: bool,
    walk: bool,
    query: String,
}

/// A search, from the words after `dizzy`.
fn search_args(args: &[OsString]) -> Result<Args, Stop> {
    let mut a = Args::default();
    let mut words: Vec<&OsStr> = Vec::new();
    let mut it = args.iter();
    while let Some(w) = it.next() {
        match w.to_str() {
            Some("-h" | "--help") => return Err(Stop::Say(HELP.into())),
            Some("-V" | "--version") => {
                return Err(Stop::Say(format!("dizzy {}", env!("CARGO_PKG_VERSION"))))
            }
            Some("-r" | "--root") => a.roots.push(it.next().ok_or("-r needs a folder")?.into()),
            Some("-n") => {
                let n = it.next().and_then(|v| v.to_str()?.parse().ok());
                a.limit = Some(n.ok_or("-n needs a number")?);
            }
            Some("-s" | "--sort") => {
                let by = match it.next().and_then(|v| v.to_str()) {
                    Some("name") => SortBy::Name,
                    Some("path") => SortBy::Path,
                    Some("size") => SortBy::Size,
                    Some("modified" | "date" | "dm") => SortBy::Modified,
                    Some("created" | "dc") => SortBy::Created,
                    Some("accessed" | "da") => SortBy::Accessed,
                    Some("owner") => SortBy::Owner,
                    Some("type") => SortBy::Type,
                    Some("ext") => SortBy::Extension,
                    Some("marks") => SortBy::Marks,
                    _ => {
                        return Err(
                            "-s takes name, path, size, modified, created, accessed, owner, \
                             type, ext or marks"
                                .into(),
                        )
                    }
                };
                a.sort = Some(by);
            }
            Some("--desc") => a.desc = true,
            Some("--walk") => a.walk = true,
            Some("-i" | "--interactive") => a.interactive = true,
            Some("-l") => a.long = true,
            Some("-c" | "--count") => a.count = true,
            Some("-0" | "--print0") => a.zero = true,
            Some("--") => words.extend(it.by_ref().map(OsString::as_os_str)),
            _ => words.push(plain(w)?),
        }
    }
    let words: Vec<_> = words.iter().map(|w| w.to_string_lossy()).collect();
    a.query = words.join(" ");
    Ok(a)
}

impl Args {
    fn sort(&self) -> Sort {
        Sort {
            by: self.sort.unwrap_or_default(),
            descending: self.desc,
        }
    }
}

/// The search as you type.
fn interactive(a: Args) -> Result<ExitCode, Stop> {
    if a.long || a.count || a.limit.is_some() {
        return Err("-i shows a list of its own; it takes no -l, -c or -n".into());
    }
    let picks = tui::possible().ok_or("-i needs a terminal to read keys from and to draw on")?;
    let order = match (a.sort, a.desc) {
        (None, false) => Order::NEWEST,
        _ => Order::of(a.sort()),
    };
    let start = tui::Start {
        text: a.query,
        roots: a.roots,
        order,
        walk: a.walk,
        zero: a.zero,
        picks,
    };
    tui::run(start).map_err(Stop::from)
}

fn main() -> ExitCode {
    // The helper that reads documents for the preview, before anything else, as in the window.
    content::worker::serve_if_asked();
    engine::tune_allocator();
    let ended = tui::hold_clipboard().unwrap_or_else(|| {
        let all: Vec<OsString> = std::env::args_os().skip(1).collect();
        match all.is_empty() && tui::possible().is_some() {
            true => interactive(Args::default()),
            false => run(&all),
        }
    });
    ended.unwrap_or_else(Stop::end)
}

fn run(all: &[OsString]) -> Result<ExitCode, Stop> {
    let Some((first, rest)) = all.split_first() else {
        return Err(Stop::Refuse(format!("what to search for?\n\n{HELP}")));
    };
    match first.to_str() {
        Some("usage") => usage::run(rest),
        Some("add") => usage::add(rest),
        Some("z") => jump::z(rest),
        Some("init") => jump::init(rest),
        Some("import") => import::run(rest),
        Some("help") if rest.is_empty() => Err(Stop::Say(HELP.into())),
        _ => match search_args(all)? {
            a if a.interactive => interactive(a),
            a => search(a),
        },
    }
}

/// Read the index of `e` for one answer, and say on standard error what the person would not
/// expect: that the settings are not in use, or that it takes long as nothing is saved.
fn read_index(e: &Engine) -> Result<(), String> {
    if let Some(SettingsProblem::Unreadable(why)) = e.settings_problem() {
        eprintln!("dizzy: {why}");
    }
    std::thread::scope(|s| {
        let (done, wait) = mpsc::channel::<()>();
        if std::io::stderr().is_terminal() {
            s.spawn(move || {
                let tick = Duration::from_millis(100);
                while wait.recv_timeout(tick) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if matches!(e.status(), Status::Indexing { .. }) {
                        eprintln!("dizzy: reading the folders...");
                        return;
                    }
                }
            });
        }
        e.index_once();
        drop(done);
    });
    match e.status() {
        Status::Failed(why) => Err(why),
        _ => Ok(()),
    }
}

fn search(a: Args) -> Result<ExitCode, Stop> {
    if let Some(why) = appcore::procs::only_in_window(&a.query) {
        return Err(why.into());
    }
    // Refuse a bad query before walking.
    engine::parse(&a.query, 0).map_err(|e| e.to_string())?;
    let sort = a.sort();
    // Without -r the engine takes the window's places, so that it finds the index the window
    // saved.
    let engine = match engine::default_index_dir().filter(|_| !a.walk) {
        Some(dir) => Engine::saved(a.roots, dir),
        None => Engine::new(a.roots),
    };
    if let Err(why) = read_index(&engine) {
        let walk = if a.walk {
            ""
        } else {
            "; --walk reads the folders instead"
        };
        eprintln!("dizzy: {why}{walk}");
        return Ok(ExitCode::FAILURE);
    }
    let h = engine.search(&a.query, sort).map_err(|e| e.to_string())?;
    let rows = |at, n| h.try_rows(at, n).map_err(|e| e.to_string());
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    if a.count {
        let n = h.count();
        rows(0, 0)?;
        let _ = writeln!(out, "{n}").and_then(|()| out.flush());
        return Ok(ExitCode::SUCCESS);
    }
    let limit = match a.limit {
        None => ROWS,
        Some(0) => usize::MAX,
        Some(n) => n,
    };
    let kept = h.attrs();
    let end = if a.zero { b"\0" } else { b"\n" };
    let mut at = 0;
    while at < limit {
        let found = rows(at, (limit - at).min(4096))?;
        if found.is_empty() {
            break;
        }
        at += found.len();
        for r in found {
            let facts = if a.long {
                long_facts(&r, kept)
            } else {
                String::new()
            };
            let row = out
                .write_all(facts.as_bytes())
                .and_then(|()| write_path(&mut out, &r.path))
                .and_then(|()| out.write_all(end));
            if row.is_err() {
                return Ok(ExitCode::SUCCESS); // A closed pipe, such as `| head`.
            }
        }
        if out.flush().is_err() {
            return Ok(ExitCode::SUCCESS);
        }
    }
    if a.limit.is_none() && at == limit && !rows(at, 1)?.is_empty() {
        let of = match h.quick_count() {
            Count::Exact(n) => format!("{at} of {n}"),
            Count::AtMost(_) => format!("the first {at}"),
        };
        eprintln!("dizzy: showing {of}; -n 0 for all");
    }
    Ok(ExitCode::SUCCESS)
}

/// What a long row has before the path: size, modified time, then the attributes of `kept` in a
/// fixed order.
fn long_facts(r: &Row, kept: AttrSet) -> String {
    use std::fmt::Write as _;
    let size = if r.is_dir {
        "<dir>".to_string()
    } else {
        r.size.to_string()
    };
    let mut line = format!("{size:>12}  {:>10}", r.modified);
    let time = |t: Option<i64>| t.map_or_else(|| "-".to_string(), |t| t.to_string());
    if kept.contains(AttrSet::CREATED) {
        let _ = write!(line, "  {:>10}", time(r.created));
    }
    if kept.contains(AttrSet::ACCESSED) {
        let _ = write!(line, "  {:>10}", time(r.accessed));
    }
    if kept.contains(AttrSet::OWNER) {
        let _ = write!(line, "  {:<8}", r.owner.as_deref().unwrap_or("-"));
    }
    if kept.contains(AttrSet::FLAGS) {
        let flags = r.flags.unwrap_or(0);
        let letters: String = [
            (Flags::HIDDEN, 'h'),
            (Flags::READONLY, 'r'),
            (Flags::SYSTEM, 's'),
        ]
        .iter()
        .map(|&(bit, c)| if flags & bit != 0 { c } else { '-' })
        .collect();
        let _ = write!(line, "  {letters}");
    }
    line.push_str("  ");
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Row {
        Row {
            name: "f.txt".into(),
            folder: PathBuf::from("/d"),
            path: PathBuf::from("/d/f.txt"),
            is_dir: false,
            size: 42,
            folder_total: false,
            modified: 1_700_000_000,
            ext: "txt".into(),
            created: Some(1_600_000_000),
            accessed: Some(1_700_000_100),
            owner: Some("alice".into()),
            flags: Some(Flags::HIDDEN | Flags::SYSTEM),
        }
    }

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_search_is_read_from_its_words() {
        let query = |q: &str| Args {
            query: q.into(),
            ..Args::default()
        };
        let read = |words: &[&str]| search_args(&os(words));
        assert_eq!(read(&["a", "!b", "-"]), Ok(query("a !b -")));
        assert_eq!(read(&["--", "--cuont", "-l"]), Ok(query("--cuont -l")));
        let a = Args {
            roots: vec!["/r".into()],
            limit: Some(0),
            sort: Some(SortBy::Size),
            desc: true,
            long: true,
            zero: true,
            ..query("x")
        };
        let words = [
            "-r", "/r", "-n", "0", "-s", "size", "--desc", "-l", "-0", "x",
        ];
        assert_eq!(read(&words), Ok(a));
        for (key, by) in [
            ("type", SortBy::Type),
            ("ext", SortBy::Extension),
            ("marks", SortBy::Marks),
        ] {
            let want = Args {
                sort: Some(by),
                ..query("x")
            };
            assert_eq!(read(&["--sort", key, "x"]), Ok(want));
        }
    }

    #[test]
    fn help_is_an_answer_and_an_unknown_option_is_not() {
        let say = |words: &[&str]| match run(&os(words)) {
            Err(Stop::Say(text)) => text,
            other => panic!("{words:?}: {other:?}"),
        };
        for words in [&["--help"][..], &["-h"], &["help"], &["x", "--help"]] {
            assert_eq!(say(words), HELP);
        }
        assert!(say(&["--version"]).starts_with("dizzy 0."));
        for cmd in ["usage", "add", "z", "init", "import"] {
            assert!(say(&[cmd, "--help"]).contains(&format!("dizzy {cmd}")));
        }
        assert!(say(&["usage", "home", "--help"]).contains("dizzy usage home"));
        for words in [
            &["--cuont", "x"][..],
            &["-n", "many", "x"],
            &["-s", "colour", "x"],
            &["-r"],
            &[],
            &["add"],
            &["add", "--hlep"],
            &["usage", "home", "--hlep"],
            &["usage", "what"],
            &["z", "-x"],
            &["init", "csh"],
            &["import", "bash"],
            &["-i", "-c", "x"],
        ] {
            let r = run(&os(words));
            assert!(matches!(r, Err(Stop::Refuse(_))), "{words:?}: {r:?}");
        }
    }

    #[test]
    fn long_rows_show_only_the_kept_attributes() {
        let none = "          42  1700000000  ";
        assert_eq!(long_facts(&row(), AttrSet::EMPTY), none);
        let all = AttrSet::CREATED
            .union(AttrSet::ACCESSED)
            .union(AttrSet::OWNER)
            .union(AttrSet::FLAGS);
        assert_eq!(
            long_facts(&row(), all),
            "          42  1700000000  1600000000  1700000100  alice     h-s  "
        );
        // Unknown values, and a folder.
        let mut r = row();
        r.is_dir = true;
        r.size = 0;
        r.created = None;
        r.owner = None;
        r.flags = Some(0);
        assert_eq!(
            long_facts(
                &r,
                AttrSet::CREATED.union(AttrSet::OWNER).union(AttrSet::FLAGS)
            ),
            "       <dir>  1700000000           -  -         ---  "
        );
    }
}

/// mimalloc in place of the system allocator, with `--features mimalloc` (docs/perf/memory.md).
#[cfg(all(feature = "mimalloc", not(miri)))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
