//! `dizzy z` and `dizzy init`: jump to folders from the shell, ranked by the usage history.
//!
//! With no keywords `z` goes home; with one that names a folder, there. Otherwise the history
//! ranks the folders it knows; when none matches, the index's folders do, shortest path first,
//! and when no folder matches, the folders of the index's files that do. `-l` lists the
//! candidates, `-i` asks which one (the shell's `dzi`). The hook records each change of folder
//! with `dizzy add`.

use crate::args::{absolute, plain, write_path, Stop};
use crate::usage::{history, home};
use engine::{fold_keywords, Engine, Sort};
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
  dizzy z [--] <keywords...>      the best folder for the keywords, as zoxide picks it
  dizzy z -l [--] <keywords...>   the candidates, with their scores
  dizzy z -i [--] <keywords...>   ask which one";

const INIT_HELP: &str = "\
  dizzy init bash|zsh|fish|powershell   the shell code for the jump command and its hook
  dizzy init --install [<shell>...]     put it in the shells' startup files
  dizzy init --uninstall [<shell>...]   take it out
  --cmd <name>                          name the jump command (default dz)";

/// The jump command's name when `--cmd` names none. Not `z`, so that it lives beside zoxide's.
pub const DEFAULT_CMD: &str = "dz";

/// Paths the index holds that match the keywords, fewest components first: `folder:` for
/// folders, `file:` for files.
fn from_index(
    e: &Engine,
    kind: &str,
    words: &[String],
    exclude: &Path,
) -> Result<Vec<PathBuf>, String> {
    const BLOCK: usize = 100_000;
    let last = words.last().map_or("", String::as_str);
    let h = e
        .search(&format!("{kind} {}", quoted(last)), Sort::default())
        .map_err(|err| err.to_string())?;
    let kw = fold_keywords(words);
    let mut found = Vec::new();
    for at in (0..).step_by(BLOCK) {
        let rows = h.try_rows(at, BLOCK).map_err(|err| err.to_string())?;
        let whole = rows.len() == BLOCK;
        let paths = rows.into_iter().map(|r| r.path);
        found.extend(paths.filter(|p| p != exclude && engine::jump_matches(p, &kw)));
        if !whole {
            break;
        }
    }
    // By name within a depth, as they came.
    found.sort_by_cached_key(|p| (p.components().count(), p.clone()));
    Ok(found)
}

/// The folders of the files that match, each once, in the files' order.
fn file_folders(files: Vec<PathBuf>, exclude: &Path) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    files
        .into_iter()
        .filter_map(|f| f.parent().map(Path::to_path_buf))
        .filter(|d| d != exclude && seen.insert(d.clone()))
        .collect()
}

/// A word as the query language reads it literally.
fn quoted(w: &str) -> String {
    format!("\"{}\"", w.replace('"', ""))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Jump,
    List,
    Ask,
}

/// A folder to jump to, with the history's score where it has one.
type Found = (Option<f64>, PathBuf);

pub fn z(args: &[OsString]) -> Result<ExitCode, Stop> {
    let mut mode = Mode::Jump;
    let mut words: Vec<&OsStr> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--") => words.extend(it.by_ref().map(OsString::as_os_str)),
            Some("-l") => mode = Mode::List,
            Some("-i") => mode = Mode::Ask,
            Some("-h" | "--help") => return Err(Stop::Say(HELP.into())),
            _ => words.push(plain(a)?),
        }
    }
    let found = match words[..] {
        [] => vec![(None, home().ok_or("no home folder")?)],
        [one] if mode == Mode::Jump && Path::new(one).is_dir() => vec![(None, absolute(one))],
        _ => {
            let words: Vec<_> = words.iter().map(|w| w.to_string_lossy().into()).collect();
            let found = answer(candidates(&words)?, mode, ask)?;
            if found.is_empty() {
                eprintln!("dizzy: no folder matches {}", words.join(" "));
                return Ok(ExitCode::FAILURE);
            }
            found
        }
    };
    let mut out = std::io::stdout().lock();
    for (score, path) in found {
        if mode == Mode::List {
            let score = score.map_or_else(|| "-".to_string(), |s| format!("{s:.2}"));
            let _ = write!(out, "{score:>7}  ");
        }
        let _ = write_path(&mut out, &path).and_then(|()| writeln!(out));
    }
    Ok(ExitCode::SUCCESS)
}

/// The candidates for the keywords, best first, with the history's score where it has one.
fn candidates(words: &[String]) -> Result<Vec<Found>, String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let e = history()?;
    let jumps = e.jump_candidates(words, Some(&cwd));
    if !jumps.is_empty() {
        return Ok(jumps.into_iter().map(|j| (Some(j.score), j.path)).collect());
    }
    crate::read_index(&e)?;
    let mut found = from_index(&e, "folder:", words, &cwd)?;
    if found.is_empty() {
        found = file_folders(from_index(&e, "file:", words, &cwd)?, &cwd);
    }
    Ok(found.into_iter().map(|p| (None, p)).collect())
}

/// Of the candidates `found`, those `mode` prints. `ask` puts the question for `Ask`.
fn answer(
    mut found: Vec<Found>,
    mode: Mode,
    ask: impl FnOnce(&[Found]) -> Result<Option<usize>, String>,
) -> Result<Vec<Found>, String> {
    if mode == Mode::Ask && !found.is_empty() {
        found.truncate(20);
        let at = ask(&found)?.ok_or("nothing picked")?;
        return Ok(vec![found.swap_remove(at)]);
    }
    found.truncate(if mode == Mode::List { 20 } else { 1 });
    Ok(found)
}

/// Ask on the terminal which of `found` to take: the list and the prompt go to stderr, so
/// that the shell's `$(...)` takes only the answer. One path needs no question.
fn ask(found: &[Found]) -> Result<Option<usize>, String> {
    if found.len() == 1 {
        return Ok(Some(0));
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err("-i needs a terminal to ask on".into());
    }
    let err = std::io::stderr();
    let mut err = err.lock();
    for (i, (_, p)) in found.iter().enumerate() {
        let _ = writeln!(err, "{:>3}  {}", i + 1, p.display());
    }
    let _ = write!(err, "which? [1] ");
    let _ = err.flush();
    let mut line = String::new();
    stdin
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(pick(found.len(), &line))
}

/// Which of `n` the answer to `ask` takes: empty for the first, a number from 1, anything else
/// for none.
fn pick(n: usize, answer: &str) -> Option<usize> {
    let a = answer.trim();
    let nth: usize = if a.is_empty() { 1 } else { a.parse().ok()? };
    nth.checked_sub(1).filter(|&at| at < n)
}

// `__DIZZY__` is the program as the shell calls it (`dizzy`, or its path when it is not on the
// PATH), `__CMD__` the jump command's name; `__CMD__i` asks which folder. `__GO__` and the shell's
// number name the file in which Alt+G, in the terminal interface, leaves the folder to go to
// (`tui::acts::go`): the shell looks for it before each prompt. A function around `dizzy` could do
// the same, but would stand in the way of every other use of it.
const BASH: &str = r#"# dizzy-spell: jump to the folders you use. In ~/.bashrc:
#   eval "$(dizzy init bash)"
export DIZZY_GO=__GO__$$
__dizzy_pwd=$PWD
__dizzy_hook() {
    # Handed on, for a prompt that shows whether the last command failed.
    local status=$? dir
    if [ -s "${DIZZY_GO:-}" ]; then
        IFS= read -r -d '' dir <"$DIZZY_GO"
        command rm -f -- "$DIZZY_GO"
        builtin cd -- "$dir"
    fi
    if [ "${__dizzy_pwd:-}" != "$PWD" ]; then
        __dizzy_pwd=$PWD
        (command __DIZZY__ add -- "$PWD" >/dev/null 2>&1 &)
    fi
    return "$status"
}
if [[ ";${PROMPT_COMMAND[*]:-};" != *";__dizzy_hook;"* ]]; then
    PROMPT_COMMAND="__dizzy_hook${PROMPT_COMMAND:+;${PROMPT_COMMAND}}"
fi
__CMD__() {
    if [ "$#" -eq 1 ] && [ "$1" = - ]; then
        builtin cd -
        return
    fi
    local dir
    dir=$(command __DIZZY__ z -- "$@") && builtin cd -- "$dir"
}
__CMD__i() {
    local dir
    dir=$(command __DIZZY__ z -i -- "$@") && builtin cd -- "$dir"
}
"#;

const ZSH: &str = r#"# dizzy-spell: jump to the folders you use. In ~/.zshrc:
#   eval "$(dizzy init zsh)"
__dizzy_hook() {
    (command __DIZZY__ add -- "$PWD" &>/dev/null &)
}
autoload -Uz add-zsh-hook
add-zsh-hook chpwd __dizzy_hook
export DIZZY_GO=__GO__$$
__dizzy_go() {
    [ -s "${DIZZY_GO:-}" ] || return
    local dir
    IFS= read -r -d '' dir <"$DIZZY_GO"
    command rm -f -- "$DIZZY_GO"
    builtin cd -- "$dir"
}
add-zsh-hook precmd __dizzy_go
__CMD__() {
    if [ "$#" -eq 1 ] && [ "$1" = - ]; then
        builtin cd -
        return
    fi
    local dir
    dir=$(command __DIZZY__ z -- "$@") && builtin cd -- "$dir"
}
__CMD__i() {
    local dir
    dir=$(command __DIZZY__ z -i -- "$@") && builtin cd -- "$dir"
}
"#;

const FISH: &str = r#"# dizzy-spell: jump to the folders you use. In ~/.config/fish/config.fish:
#   dizzy init fish | source
function __dizzy_hook --on-variable PWD
    status --is-command-substitution; and return
    command __DIZZY__ add -- $PWD >/dev/null 2>&1 &
    disown 2>/dev/null
end
set -gx DIZZY_GO __GO__$fish_pid
function __dizzy_go --on-event fish_prompt
    test -s "$DIZZY_GO"; or return
    read -lz dir <$DIZZY_GO
    command rm -f -- $DIZZY_GO
    cd $dir
end
function __CMD__
    if test (count $argv) -eq 1; and test "$argv[1]" = -
        cd -
        return
    end
    set -l dir (command __DIZZY__ z -- $argv); and cd $dir
end
function __CMD__i
    set -l dir (command __DIZZY__ z -i -- $argv); and cd $dir
end
"#;

const POWERSHELL: &str = r#"# dizzy-spell: jump to the folders you use. In your profile ($PROFILE):
#   Invoke-Expression (& { (dizzy init powershell | Out-String) })
$global:__dizzy_pwd = $PWD.ProviderPath
function global:__dizzy_hook {
    if ($PWD.Provider.Name -ne 'FileSystem') { return }
    $p = $PWD.ProviderPath
    if ($p -ne $global:__dizzy_pwd) {
        $global:__dizzy_pwd = $p
        $code = $global:LASTEXITCODE
        & __DIZZY__ add '--' $p 2>$null | Out-Null
        $global:LASTEXITCODE = $code
    }
}
$env:DIZZY_GO = __GO__ + $PID
function global:__dizzy_go {
    $go = $env:DIZZY_GO
    if (-not $go -or -not [IO.File]::Exists($go)) { return }
    $dir = [IO.File]::ReadAllText($go)
    [IO.File]::Delete($go)
    if ($dir) { Set-Location -LiteralPath $dir }
}
if (-not $global:__dizzy_prompt) {
    $global:__dizzy_prompt = $function:prompt
    function global:prompt {
        # The old prompt may show `$?`, whether the last command failed: it is made so again.
        $ok = $?
        __dizzy_go
        if (-not $ok) { Write-Error '' -ErrorAction Ignore }
        & $global:__dizzy_prompt
        __dizzy_hook
    }
}
# dizzy prints UTF-8; PowerShell reads a program's output in the console's code page, which
# would garble a folder's name outside it.
function global:__dizzy_run {
    $enc = [Console]::OutputEncoding
    try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}
    try { & __DIZZY__ @args } finally { try { [Console]::OutputEncoding = $enc } catch {} }
}
function global:__CMD__ {
    if ($args.Count -eq 1 -and $args[0] -eq '-') { Set-Location -; return }
    # Quoted: a bare -- is PowerShell's own and may not reach dizzy.
    $dir = __dizzy_run z '--' @args
    if ($LASTEXITCODE -eq 0 -and $dir) { Set-Location -LiteralPath $dir }
}
function global:__CMD__i {
    $dir = __dizzy_run z -i '--' @args
    if ($LASTEXITCODE -eq 0 -and $dir) { Set-Location -LiteralPath $dir }
}
"#;

/// The shells `init` knows, by the names it takes.
pub const SHELLS: [&str; 4] = ["bash", "zsh", "fish", "powershell"];

/// The shell code for `shell`, its jump command named `cmd`, calling the program as `prog`
/// (already quoted for that shell). `go` is what the files for `__GO__` start with.
fn script(shell: &str, cmd: &str, prog: &str, go: &Path) -> Option<String> {
    let s = match shell {
        "bash" => BASH,
        "zsh" => ZSH,
        "fish" => FISH,
        "powershell" | "pwsh" => POWERSHELL,
        _ => return None,
    };
    let go = quote_for(shell, &go.display().to_string());
    let s = s.replace("__CMD__", cmd).replace("__DIZZY__", prog);
    Some(s.replace("__GO__", &go))
}

/// A path quoted for `shell`: inside single quotes, which each of these shells takes
/// literally but for its own escapes.
///
/// For PowerShell the result is ASCII: a character outside it is spelled `[char]0x..` and
/// joined on, as in `('C:\Users\Jos' + [char]0x00E9 + '\dizzy.exe')`. Windows PowerShell 5.1
/// reads a profile without a byte order mark, and a program's output (`dizzy init`'s), in the
/// ANSI or console code page, either of which would garble the name otherwise.
pub fn quote_for(shell: &str, path: &str) -> String {
    match shell {
        "powershell" | "pwsh" => {
            // PowerShell also closes a single-quoted string at the typographic quotes, but those
            // are not ASCII, so they are spelled with [char] below.
            let lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
            if path.is_ascii() {
                return lit(path);
            }
            let mut parts = Vec::new();
            let mut run = String::new();
            for c in path.chars() {
                if c.is_ascii() {
                    run.push(c);
                    continue;
                }
                // The first term is a string, so that `+` joins strings rather than adds chars.
                if !run.is_empty() || parts.is_empty() {
                    parts.push(lit(&run));
                    run.clear();
                }
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    parts.push(format!("[char]0x{u:04X}"));
                }
            }
            if !run.is_empty() {
                parts.push(lit(&run));
            }
            format!("({})", parts.join(" + "))
        }
        "fish" => format!("'{}'", path.replace('\\', "\\\\").replace('\'', "\\'")),
        _ => format!("'{}'", path.replace('\'', r#"'\''"#)),
    }
}

/// How a shell should call this program: `dizzy` when that name on the PATH is this very
/// program, otherwise its full path, so a copy that was only downloaded works too.
pub fn program_for(shell: &str) -> String {
    match own_path() {
        Some(me) if on_path_as(&me) => "dizzy".into(),
        Some(me) => quote_for(shell, &plain_path(&me.display().to_string())),
        None => "dizzy".into(),
    }
}

/// This program, links followed. On Windows in the verbatim form `canonicalize` gives
/// (`\\?\C:\...`), which is for comparing with another canonical path, not for shell code:
/// see `plain_path`.
fn own_path() -> Option<PathBuf> {
    std::env::current_exe().ok()?.canonicalize().ok()
}

/// `path` without the verbatim prefix of Windows' `canonicalize`, as people and shells write
/// it: `\\?\C:\x` is `C:\x`, `\\?\UNC\srv\share\x` is `\\srv\share\x`. A verbatim path with
/// no plainer spelling (`\\?\Volume{...}`, or one too long for a plain path) stays as it is.
fn plain_path(path: &str) -> String {
    const MAX_PATH: usize = 260;
    let plain = oskit::path::plain(path);
    match plain.len() < MAX_PATH {
        true => plain.into_owned(),
        false => path.to_string(),
    }
}

/// Whether the first `dizzy` on the PATH is `me`.
fn on_path_as(me: &Path) -> bool {
    oskit::program("dizzy")
        .and_then(|f| f.canonicalize().ok())
        .is_some_and(|f| f == me)
}

pub fn init(args: &[OsString]) -> Result<ExitCode, Stop> {
    let mut cmd = DEFAULT_CMD.to_string();
    let mut shells = Vec::new();
    let mut action = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--cmd") => {
                let name = it.next().and_then(|c| c.to_str());
                let ok = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
                let name = name.filter(|c| !c.is_empty() && c.chars().all(ok));
                cmd = name
                    .ok_or("--cmd needs a name of letters, digits, - and _")?
                    .into();
            }
            Some("--install") => action = Some(true),
            Some("--uninstall") => action = Some(false),
            Some("-h" | "--help") => return Err(Stop::Say(INIT_HELP.into())),
            Some(s) if SHELLS.contains(&s) || s == "pwsh" => shells.push(s.to_string()),
            _ => {
                let shell = plain(a)?.to_string_lossy();
                return Err(Stop::Refuse(format!("no shell {shell}:\n{INIT_HELP}")));
            }
        }
    }
    match (action, shells.as_slice()) {
        (Some(install), _) => Ok(crate::profile::run(install, &shells, &cmd)),
        (None, [shell]) => {
            let go = oskit::dirs::data().ok_or("no home folder")?;
            let go = go.join("dizzy-spell").join("go.");
            let s = script(shell, &cmd, &program_for(shell), &go).expect("a known shell");
            print!("{s}");
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(Stop::Refuse(format!("name one shell:\n{INIT_HELP}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(shell: &str, cmd: &str, prog: &str) -> Option<String> {
        super::script(shell, cmd, prog, Path::new("/d/go."))
    }

    #[test]
    fn each_shell_gets_its_commands_and_hook() {
        for shell in SHELLS {
            let s = script(shell, "j", "dizzy").unwrap();
            // PowerShell calls the program through `__dizzy_run`, which reads its output as UTF-8.
            let z = if shell == "powershell" {
                "__dizzy_run z"
            } else {
                "dizzy z"
            };
            assert!(s.contains("dizzy add"), "{shell}");
            assert!(s.contains(z), "{shell}");
            assert!(s.contains(&format!("{z} -i")), "{shell}");
            assert!(!s.contains("__CMD__"), "{shell}");
            assert!(!s.contains("__DIZZY__"), "{shell}");
            assert!(s.contains("'/d/go.'") && !s.contains("__GO__"), "{shell}");
        }
        assert!(script("bash", "j", "dizzy").unwrap().contains("\nj() {"));
        assert!(script("bash", "j", "dizzy").unwrap().contains("\nji() {"));
    }

    #[test]
    fn the_jump_command_passes_every_word_as_a_keyword() {
        // So `dz -l x` looks for a folder, never prints a list for `cd` to take as one.
        for (shell, call, ask) in [
            ("bash", r#"dizzy z -- "$@""#, r#"dizzy z -i -- "$@""#),
            ("zsh", r#"dizzy z -- "$@""#, r#"dizzy z -i -- "$@""#),
            ("fish", "dizzy z -- $argv", "dizzy z -i -- $argv"),
            (
                "powershell",
                "__dizzy_run z '--' @args",
                "__dizzy_run z -i '--' @args",
            ),
        ] {
            let s = script(shell, "dz", "dizzy").unwrap();
            assert!(s.contains(call), "{shell}");
            assert!(s.contains(ask), "{shell}");
            let z = call.split(" z ").next().unwrap().to_string() + " z";
            assert_eq!(s.matches(&z).count(), 2, "{shell}");
        }
        let ps = script("powershell", "dz", "dizzy").unwrap();
        assert!(ps.contains("try { & dizzy @args } finally"));
        assert!(script("csh", "dz", "dizzy").is_none());
    }

    #[test]
    fn a_program_off_the_path_is_called_by_its_quoted_path() {
        let p = "/opt/it's/dizzy";
        assert_eq!(quote_for("bash", p), r#"'/opt/it'\''s/dizzy'"#);
        assert_eq!(quote_for("fish", p), r#"'/opt/it\'s/dizzy'"#);
        assert_eq!(
            quote_for("powershell", r"C:\it's\dizzy.exe"),
            r"'C:\it''s\dizzy.exe'"
        );
        assert_eq!(quote_for("fish", r"C:\a"), r"'C:\\a'");
        let s = script(
            "powershell",
            "dz",
            &quote_for("powershell", r"C:\x y\dizzy.exe"),
        )
        .unwrap();
        assert!(s.contains(r"& 'C:\x y\dizzy.exe' @args"));
        let s = script("bash", "dz", &quote_for("bash", "/x y/dizzy")).unwrap();
        assert!(s.contains(r#"command '/x y/dizzy' z -- "$@""#));
    }

    #[test]
    fn a_powershell_path_is_spelled_in_ascii() {
        assert_eq!(
            quote_for("powershell", r"C:\Users\José\dizzy.exe"),
            r"('C:\Users\Jos' + [char]0x00E9 + '\dizzy.exe')"
        );
        // A leading character outside ASCII still joins strings, and one outside the BMP is
        // two UTF-16 units; a quote beside them is still doubled.
        assert_eq!(
            quote_for("powershell", "é'😀"),
            "('' + [char]0x00E9 + '''' + [char]0xD83D + [char]0xDE00)"
        );
        assert_eq!(quote_for("powershell", "‘x"), "('' + [char]0x2018 + 'x')");
        assert!(quote_for("powershell", r"日本\dizzy.exe").is_ascii());
    }

    #[test]
    fn windows_verbatim_paths_lose_their_prefix() {
        assert_eq!(
            plain_path(r"\\?\C:\Users\a\dizzy.exe"),
            r"C:\Users\a\dizzy.exe"
        );
        assert_eq!(
            plain_path(r"\\?\UNC\srv\share\dizzy.exe"),
            r"\\srv\share\dizzy.exe"
        );
        assert_eq!(plain_path(r"C:\plain\dizzy.exe"), r"C:\plain\dizzy.exe");
        assert_eq!(plain_path("/usr/bin/dizzy"), "/usr/bin/dizzy");
        // No plainer spelling: kept.
        let volume = r"\\?\Volume{1234}\dizzy.exe";
        assert_eq!(plain_path(volume), volume);
        assert_eq!(plain_path(r"\\?\C:"), r"\\?\C:");
        let long = format!(r"\\?\C:\{}\dizzy.exe", "a".repeat(300));
        assert_eq!(plain_path(&long), long);
    }

    #[test]
    fn each_mode_takes_its_part_of_what_was_found() {
        let never = |_: &[Found]| panic!("nothing to choose from");
        for mode in [Mode::Jump, Mode::List, Mode::Ask] {
            assert_eq!(answer(Vec::new(), mode, never), Ok(Vec::new()));
        }
        let (a, b) = ((Some(2.0), "/a".into()), (None, "/b".into()));
        let found = vec![a.clone(), b.clone()];
        let cancel = answer(found.clone(), Mode::Ask, |_| Ok(None));
        assert_eq!(cancel, Err("nothing picked".to_string()));
        let second = answer(found.clone(), Mode::Ask, |_| Ok(Some(1)));
        assert_eq!(second, Ok(vec![b]));
        assert_eq!(answer(found.clone(), Mode::Jump, never), Ok(vec![a]));
        assert_eq!(answer(found.clone(), Mode::List, never), Ok(found));
    }

    #[test]
    fn the_answer_picks_by_number_and_enter_takes_the_first() {
        for (typed, want) in [
            ("\n", Some(0)),
            (" 2 \r\n", Some(1)),
            ("3", None),
            ("0", None),
            ("q", None),
        ] {
            assert_eq!(pick(2, typed), want, "{typed:?}");
        }
    }

    #[test]
    fn a_files_folder_counts_once_and_never_the_current_one() {
        let files = ["/p/a.txt", "/p/b.txt", "/q/c.txt", "/here/d.txt"].map(PathBuf::from);
        assert_eq!(
            file_folders(files.to_vec(), Path::new("/here")),
            ["/p", "/q"].map(PathBuf::from)
        );
    }
}
