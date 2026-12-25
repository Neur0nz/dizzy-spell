//! `dizzy usage` and `dizzy add`: the usage history from the command line.

use crate::args::{absolute, words, Stop};
use engine::{Engine, Sort, TopHit, Use};
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
  dizzy usage [list] [-n <count>]      the history, highest short-term score first
  dizzy usage top <query...>           the top hits for a query, and why
  dizzy usage suggest [-n <count>]     what the first view suggests, and why
  dizzy usage pin <path> <words...>    always the first top hit for text starting with the words
  dizzy usage unpin <path> <words...>
  dizzy usage home|unhome <path>       pin to the first view, or stop
  dizzy usage lower|unlower <path>     never suggest it, or allow it again
  dizzy usage forget <path>            delete its history, and that of everything under it
  dizzy usage clear --yes              delete the whole history
  dizzy usage replay                   how many keystrokes past opens would take now
  dizzy usage file                     where the history is kept";

const ADD_HELP: &str = "\
  dizzy add <path>   record a jump into a folder, as the shell hook does";

/// An engine with the usual history attached, and no index read yet.
pub(crate) fn history() -> Result<Engine, String> {
    let dir = engine::default_index_dir().ok_or("no folder for the history; is HOME set?")?;
    // The window's places, as the window walks them.
    let e = Engine::saved(Vec::new(), dir.clone());
    e.attach_history(engine::usage_path(&dir));
    if let Some(err) = e.history_error() {
        return Err(err);
    }
    Ok(e)
}

fn ago(now: i64, t: Option<i64>) -> String {
    match t {
        None => "-".into(),
        Some(t) => {
            let d = now - t;
            if d < 3_600 {
                format!("{}m", d / 60)
            } else if d < 86_400 {
                format!("{}h", d / 3_600)
            } else {
                format!("{}d", d / 86_400)
            }
        }
    }
}

/// The count after `-n`, and no other word.
fn count(args: &[OsString]) -> Result<usize, Stop> {
    if let [n, v] = args {
        if n == "-n" {
            let n = v.to_str().and_then(|v| v.parse().ok());
            return n.ok_or("-n needs a number".into());
        }
    }
    match words(args, HELP)?[..] {
        [] => Ok(20),
        _ => Err(unknown(args)),
    }
}

/// What `args` ask for is none of the commands.
fn unknown(args: &[OsString]) -> Stop {
    let said: Vec<_> = args.iter().map(|w| w.to_string_lossy()).collect();
    Stop::Refuse(format!("not a usage command: {}\n{HELP}", said.join(" ")))
}

fn print_hits(hits: &[TopHit]) {
    let now = oskit::now();
    let out = std::io::stdout();
    let mut out = out.lock();
    for h in hits {
        if writeln!(
            out,
            "{:>7.2}  {}\n         {}",
            h.score,
            h.row.path.display(),
            h.why.describe(now)
        )
        .is_err()
        {
            return;
        }
    }
}

fn one_path(args: &[OsString], help: &str) -> Result<PathBuf, Stop> {
    match words(args, help)?[..] {
        [p] => Ok(absolute(p)),
        _ => Err(Stop::Refuse(format!("one path, please:\n{help}"))),
    }
}

pub fn run(args: &[OsString]) -> Result<ExitCode, Stop> {
    go(args).map(|()| ExitCode::SUCCESS)
}

/// Say that `path` was marked, once the mark is kept: `done` with the path in it.
fn marked(e: &Engine, path: &Path, done: &str) -> Result<(), Stop> {
    if let Some(err) = e.history_error() {
        return Err(Stop::Refuse(format!("not kept: {err}")));
    }
    if !path.exists() {
        eprintln!("dizzy: nothing is there now: {}", path.display());
    }
    println!("{done} {}", path.display());
    Ok(())
}

fn go(args: &[OsString]) -> Result<(), Stop> {
    let (cmd, rest) = match args.split_first() {
        None => ("list", args),
        Some((c, _)) if c == "-n" => ("list", args),
        Some((c, rest)) => (c.to_str().unwrap_or_default(), rest),
    };
    match cmd {
        "-h" | "--help" => Err(Stop::Say(HELP.into())),
        "list" => {
            let n = count(rest)?;
            let e = history()?;
            let now = oskit::now();
            let out = std::io::stdout();
            let mut out = out.lock();
            for u in e.used_items().into_iter().take(n) {
                let mut marks = Vec::new();
                if u.home {
                    marks.push("home".to_string());
                }
                if u.lowered {
                    marks.push("lowered".to_string());
                }
                marks.extend(u.pins.iter().map(|p| format!("pin:{p}")));
                let line = format!(
                    "{:>7.2} {:>7.2} {:>5} {:>5}  {}{}",
                    u.short,
                    u.long,
                    u.uses,
                    ago(now, u.last_used),
                    u.path.display(),
                    if marks.is_empty() {
                        String::new()
                    } else {
                        format!("  [{}]", marks.join(", "))
                    }
                );
                if writeln!(out, "{line}").is_err() {
                    break;
                }
            }
            Ok(())
        }
        "top" => {
            let typed = text(&words(rest, HELP)?);
            let e = history()?;
            crate::read_index(&e)?;
            let h = e
                .search(&typed, Sort::default())
                .map_err(|err| err.to_string())?;
            let hits = e.top_hits(&h, 5);
            h.try_rows(0, 0).map_err(|err| err.to_string())?;
            print_hits(&hits);
            Ok(())
        }
        "suggest" => {
            let n = count(rest)?;
            let e = history()?;
            crate::read_index(&e)?;
            print_hits(&e.suggestions(n));
            Ok(())
        }
        "pin" | "unpin" => {
            let [p, typed @ ..] = &words(rest, HELP)?[..] else {
                return Err(unknown(args));
            };
            if typed.is_empty() {
                return Err("pin needs the words to pin it for".into());
            }
            let (e, p, typed) = (history()?, absolute(p), text(typed));
            e.pin_for_text(&p, &typed, cmd == "pin");
            let done = if cmd == "pin" {
                "pinned"
            } else {
                "no longer pinned"
            };
            marked(&e, &p, &format!("{done} for \"{typed}\":"))
        }
        "home" | "unhome" => {
            let (e, p) = (history()?, one_path(rest, HELP)?);
            e.pin_home(&p, cmd == "home");
            marked(
                &e,
                &p,
                match cmd {
                    "home" => "pinned to the first view:",
                    _ => "no longer pinned to the first view:",
                },
            )
        }
        "lower" | "unlower" => {
            let (e, p) = (history()?, one_path(rest, HELP)?);
            e.lower(&p, cmd == "lower");
            marked(
                &e,
                &p,
                match cmd {
                    "lower" => "not suggested any more:",
                    _ => "may be suggested again:",
                },
            )
        }
        "forget" => {
            let p = one_path(rest, HELP)?;
            let n = history()?.forget(&p).map_err(|e| e.to_string())?;
            println!("forgot {n} events");
            Ok(())
        }
        "clear" => {
            if !matches!(rest, [yes] if yes == "--yes") {
                words(rest, HELP)?;
                return Err("this deletes the whole history; say `dizzy usage clear --yes`".into());
            }
            history()?
                .clear_history()
                .map_err(|e| Stop::Refuse(e.to_string()))
        }
        "replay" => {
            let r = history()?.replay_history();
            println!(
                "{} uses replayed; {} of items never used before.\n\
                 {} with typed text: {:.2} keystrokes each by usage, {:.2} by most recent \
                 (mean reciprocal rank {:.2}).\n\
                 In the first five suggestions before typing: {:.0}% by usage, {:.0}% by most \
                 recent.\n\
                 Similar picks (typed words not all in the name): {} of {} uses with typed \
                 text ({:.1}%); {:.2} keystrokes each for the {} of items used before.",
                r.uses,
                r.new_items,
                r.typed,
                r.keys,
                r.keys_recent,
                r.mrr,
                r.empty_top5 * 100.0,
                r.empty_top5_recent * 100.0,
                r.similar_picks,
                r.with_text,
                r.similar_picks as f64 * 100.0 / r.with_text.max(1) as f64,
                r.keys_similar,
                r.similar_typed
            );
            Ok(())
        }
        "file" => {
            let e = history()?;
            println!(
                "{}",
                e.history_path()
                    .map_or("(in memory)".into(), |p| p.display().to_string())
            );
            Ok(())
        }
        _ => Err(unknown(args)),
    }
}

/// Words as typed in the search box.
fn text(words: &[&OsStr]) -> String {
    let words: Vec<_> = words.iter().map(|w| w.to_string_lossy()).collect();
    words.join(" ")
}

/// `dizzy add <path>`: a jump into a folder, from a shell hook. Silent, and never fails the
/// shell: errors go to standard error only.
pub fn add(args: &[OsString]) -> Result<ExitCode, Stop> {
    let p = one_path(args, ADD_HELP)?;
    // Every new shell starts at home: that says nothing about where the person goes.
    if [home(), oskit::dirs::home()].contains(&Some(p.clone())) {
        return Ok(ExitCode::SUCCESS);
    }
    let kept = history().and_then(|e| {
        e.record_use(&p, Use::Jump, "");
        e.history_error().map_or(Ok(()), Err)
    });
    if let Err(err) = kept {
        eprintln!("dizzy: {err}");
    }
    Ok(ExitCode::SUCCESS)
}

/// Where the shells' `cd ~` goes: on Windows the profile, also where `HOME` names another
/// folder, which PowerShell does not ask.
pub(crate) fn home() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").filter(|_| cfg!(windows));
    let profile = profile.map(PathBuf::from).filter(|p| p.is_absolute());
    profile.or_else(oskit::dirs::home)
}
