//! `dizzy init --install` and `--uninstall`: put the jump command in the shells' startup files,
//! or take it out.
//!
//! Each startup file gets one block between two marker lines, which `--install` replaces
//! (so running it twice changes nothing) and `--uninstall` removes; nothing outside the block
//! is touched. A begin line with no end line after it is left alone, and so is the whole file:
//! where the block ends is then a guess, and a wrong one would drop the user's own lines. The
//! block runs `dizzy init` only when the program is still there, so a shell still starts
//! cleanly after the program is deleted without `--uninstall`.
//!
//! The edit is written to a file beside the real one and renamed over it, so a failed write
//! never leaves half a profile. A startup file that is a symbolic link (stow, chezmoi) stays
//! one: the file it points to is the one rewritten, with its permissions. (On Windows the new
//! file takes its folder's ACL, as any file saved by an editor that does the same.)
//!
//! Line ends: the bash, zsh and fish blocks always end their lines with `\n`, which those shells
//! need even on Windows (Git Bash reads `\r` as part of the command). The PowerShell block
//! follows its file, and in a new file on Windows uses `\r\n`.
//!
//! Encodings: the edit works on bytes, so a profile in another encoding keeps its bytes outside
//! the block. The exceptions are PowerShell's: a UTF-16 profile (what Windows PowerShell 5.1's
//! `>` writes) is edited as UTF-16, and a new PowerShell profile starts with a UTF-8 byte order
//! mark, without which 5.1 reads it in the ANSI code page. The PowerShell block itself is always
//! ASCII (see `jump::quote_for`), so it reads the same in a file in any of those encodings.
//!
//! With no shells named, `--install` picks the ones in use: a shell whose startup file exists,
//! the login shell (`$SHELL`), and PowerShell on Windows (or where `pwsh` is on the PATH). It
//! skips a PowerShell whose execution policy runs no profile (Restricted, the default on client
//! Windows, or AllSigned), since every new window would then show an error, and says how to
//! allow it; it never changes the policy itself. `--uninstall` with none named looks in every
//! startup file it knows, whatever the policy.

use crate::jump::{program_for, SHELLS};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const BEGIN: &[u8] = b"# >>> dizzy-spell >>>";
const END: &[u8] = b"# <<< dizzy-spell <<<";
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// A startup file, and why `--install` must leave it alone, if it must.
struct Startup {
    path: PathBuf,
    blocked: Option<String>,
}

impl Startup {
    fn open(path: PathBuf) -> Self {
        Startup {
            path,
            blocked: None,
        }
    }
}

pub fn run(install: bool, named: &[String], cmd: &str) -> ExitCode {
    let shells: Vec<String> = if named.is_empty() {
        SHELLS
            .iter()
            .filter(|s| !install || in_use(s))
            .map(|s| s.to_string())
            .collect()
    } else {
        named
            .iter()
            .map(|s| {
                if s == "pwsh" {
                    "powershell".into()
                } else {
                    s.clone()
                }
            })
            .collect()
    };
    let mut failed = false;
    let mut changed = false;
    let mut seen = std::collections::HashSet::new();
    for shell in &shells {
        for Startup {
            path: file,
            blocked,
        } in startup_files(shell)
        {
            if !seen.insert(file.clone()) {
                continue;
            }
            if let (true, Some(why)) = (install, &blocked) {
                failed = true;
                eprintln!("dizzy: skipped {}: {why}", file.display());
                continue;
            }
            let res = if install {
                write_block(&file, Some(&block(shell, cmd, &program_for(shell))), shell)
            } else {
                write_block(&file, None, shell)
            };
            match res {
                Ok(true) => {
                    changed = true;
                    let what = if install { "added to" } else { "removed from" };
                    println!("{what} {}", file.display());
                }
                Ok(false) => {
                    if install || !named.is_empty() {
                        let what = if install { "already in" } else { "not in" };
                        println!("{what} {}", file.display());
                    }
                }
                Err(e) => {
                    failed = true;
                    eprintln!("dizzy: {}: {e}", file.display());
                }
            }
        }
    }
    if install && seen.is_empty() {
        eprintln!("dizzy: found no shell to set up; name one: bash, zsh, fish or powershell");
        return ExitCode::FAILURE;
    }
    if install && changed {
        println!(
            "Open a new terminal, then `{cmd} <words>` jumps to a folder and `{cmd}i` asks which."
        );
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The block for `shell`'s startup file, marker lines included, its lines ending in `\n`.
pub fn block(shell: &str, cmd: &str, prog: &str) -> String {
    let line = match shell {
        "fish" => {
            let test = if prog == "dizzy" {
                "type -q dizzy".to_string()
            } else {
                format!("test -x {prog}")
            };
            format!("if {test}\n    {prog} init fish --cmd {cmd} | source\nend")
        }
        "powershell" | "pwsh" => format!(
            "if (Get-Command {prog} -ErrorAction SilentlyContinue) {{\n    \
             Invoke-Expression (& {{ (& {prog} init powershell --cmd {cmd} | Out-String) }})\n}}"
        ),
        _ => format!(
            "if command -v {prog} >/dev/null 2>&1; then\n    \
             eval \"$({prog} init {shell} --cmd {cmd})\"\nfi"
        ),
    };
    format!(
        "{}\n# `{cmd}` jumps to folders; `dizzy init --uninstall` removes this block.\n{line}\n{}\n",
        String::from_utf8_lossy(BEGIN),
        String::from_utf8_lossy(END)
    )
}

/// Whether the user seems to use `shell`.
fn in_use(shell: &str) -> bool {
    if shell == "powershell" {
        return cfg!(windows) || oskit::program("pwsh").is_some();
    }
    let login = std::env::var("SHELL").unwrap_or_default();
    if Path::new(&login).file_name().and_then(|n| n.to_str()) == Some(shell) {
        return true;
    }
    match shell {
        "fish" => oskit::dirs::xdg_config().is_some_and(|c| c.join("fish").is_dir()),
        _ => startup_files(shell).iter().any(|f| f.path.is_file()),
    }
}

/// The startup files `shell` reads for interactive use.
fn startup_files(shell: &str) -> Vec<Startup> {
    let home = oskit::dirs::home();
    let paths: Vec<PathBuf> = match shell {
        "bash" => home.map(|h| h.join(".bashrc")).into_iter().collect(),
        "zsh" => std::env::var_os("ZDOTDIR")
            .map(PathBuf::from)
            .or(home)
            .map(|d| d.join(".zshrc"))
            .into_iter()
            .collect(),
        "fish" => oskit::dirs::xdg_config()
            .map(|c| c.join("fish").join("config.fish"))
            .into_iter()
            .collect(),
        "powershell" => return powershell_profiles(),
        _ => Vec::new(),
    };
    paths.into_iter().map(Startup::open).collect()
}

/// Asks PowerShell for its profile and its execution policy, one per line, as base64 of UTF-8:
/// left to itself, PowerShell writes to a pipe in the console's code page, which would garble
/// a user name outside it.
const PROFILE_QUERY: &str =
    "$s = $PROFILE.CurrentUserCurrentHost + \"`n\" + (Get-ExecutionPolicy); \
     [Console]::Out.Write([Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($s)))";

/// The current user's profile of each PowerShell there is, as that PowerShell names it, since
/// Documents may have been moved (to OneDrive, say), with its effective execution policy.
fn powershell_profiles() -> Vec<Startup> {
    let mut v: Vec<Startup> = Vec::new();
    for exe in ["powershell", "pwsh"] {
        if oskit::program(exe).is_none() {
            continue;
        }
        let out = Command::new(exe)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                PROFILE_QUERY,
            ])
            .output();
        let Ok(o) = out else { continue };
        if !o.status.success() {
            continue;
        }
        let Some((path, policy)) = parse_profile_answer(&o.stdout) else {
            continue;
        };
        if !v.iter().any(|s| s.path == path) {
            v.push(Startup {
                path,
                blocked: policy_blocks(&policy),
            });
        }
    }
    v
}

/// `PROFILE_QUERY`'s answer: the profile's path and the policy's name.
fn parse_profile_answer(stdout: &[u8]) -> Option<(PathBuf, String)> {
    let text = String::from_utf8(base64_decode(stdout.trim_ascii())?).ok()?;
    let (path, policy) = text.split_once('\n')?;
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    Some((PathBuf::from(path), policy.trim().to_string()))
}

/// Why a PowerShell with this effective execution policy would not run a profile we write.
/// `Undefined` everywhere means `Restricted` on client Windows.
fn policy_blocks(policy: &str) -> Option<String> {
    let allow = "to allow profiles, run `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned` \
                 in PowerShell, then `dizzy init --install powershell`";
    if policy.eq_ignore_ascii_case("Restricted") || policy.eq_ignore_ascii_case("Undefined") {
        Some(format!(
            "PowerShell's execution policy is {policy}, so it runs no profile and every new \
             window would show an error; {allow}"
        ))
    } else if policy.eq_ignore_ascii_case("AllSigned") {
        Some(format!(
            "PowerShell's execution policy is AllSigned, so it runs only signed profiles and \
             every new window would show an error; sign the profile yourself, or {allow}"
        ))
    } else {
        None
    }
}

/// Standard base64 (with or without padding); `None` for anything else.
fn base64_decode(s: &[u8]) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let s = s.strip_suffix(b"==").or(s.strip_suffix(b"=")).unwrap_or(s);
    if s.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c)? << (18 - 6 * i);
        }
        out.extend_from_slice(&n.to_be_bytes()[1..chunk.len()]);
    }
    Some(out)
}

/// The file `path` names once its symbolic links are followed, even when the last one points
/// at nothing yet. Not `canonicalize`, which needs the file to exist.
fn follow_links(path: &Path) -> io::Result<PathBuf> {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                let target = std::fs::read_link(&p)?;
                p = match p.parent() {
                    Some(dir) => dir.join(target),
                    None => target,
                };
            }
            _ => return Ok(p),
        }
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

/// Put `block` in `file`, `shell`'s startup file, in place of the old one, or with `None`
/// take the old one out; whether the file changed.
fn write_block(file: &Path, block: Option<&str>, shell: &str) -> io::Result<bool> {
    let file = follow_links(file)?;
    let (old, perms) = match std::fs::read(&file) {
        Ok(b) => (b, Some(std::fs::metadata(&file)?.permissions())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if block.is_none() {
                return Ok(false);
            }
            (Vec::new(), None)
        }
        Err(e) => return Err(e),
    };
    let powershell = matches!(shell, "powershell" | "pwsh");
    let (text, utf16) = decode(&old)?;
    let crlf = block_crlf(&text, powershell, cfg!(windows));
    let mut new =
        edit(&text, block, crlf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if powershell && !utf16 && old.is_empty() {
        new.splice(0..0, UTF8_BOM.iter().copied());
    }
    let new = if utf16 { encode_utf16(&new) } else { new };
    if new == old {
        return Ok(false);
    }
    if perms.as_ref().is_some_and(|p| p.readonly()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the file is read-only; nothing was changed",
        ));
    }
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty());
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
    }
    oskit::file::replace(&file, &new).map(|()| true)
}

/// The file's text as UTF-8 bytes, and whether it was UTF-16 (little-endian, with its byte
/// order mark, which Windows PowerShell 5.1 writes); other bytes pass as they are.
fn decode(old: &[u8]) -> io::Result<(Vec<u8>, bool)> {
    let bad = |what: &str| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{what}; nothing was changed"),
        )
    };
    if let Some(rest) = old.strip_prefix(b"\xff\xfe") {
        if rest.len() % 2 != 0 {
            return Err(bad("the file is not valid UTF-16"));
        }
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let s = String::from_utf16(&units).map_err(|_| bad("the file is not valid UTF-16"))?;
        return Ok((s.into_bytes(), true));
    }
    if old.starts_with(b"\xfe\xff") {
        return Err(bad(
            "the file is big-endian UTF-16, which this does not edit",
        ));
    }
    Ok((old.to_vec(), false))
}

/// UTF-8 bytes (valid, since they came from `decode` and a `str` block) as UTF-16LE with its
/// byte order mark.
fn encode_utf16(utf8: &[u8]) -> Vec<u8> {
    let s = String::from_utf8_lossy(utf8);
    let mut out = vec![0xff, 0xfe];
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Whether the block's lines in `text` end in `\r\n`: never for bash, zsh and fish; for
/// PowerShell as the file's do, or the platform's in a file with nothing in it yet.
fn block_crlf(text: &[u8], powershell: bool, windows: bool) -> bool {
    if !powershell {
        return false;
    }
    let body = text.strip_prefix(UTF8_BOM).unwrap_or(text);
    if body.is_empty() {
        windows
    } else {
        body.windows(2).any(|w| w == b"\r\n")
    }
}

/// `text` with its block replaced by `block` (appended where it has none), or removed. Bytes,
/// not text, so a profile in another encoding comes back as it was outside the block. The
/// block's lines, and the blank line before an appended one, end in `\r\n` when `crlf`.
/// Refuses, changing nothing, when a begin line has no end line after it.
fn edit(text: &[u8], block: Option<&str>, crlf: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() + 256);
    // A byte order mark is not part of the first line, which may be the begin line.
    let body = match text.strip_prefix(UTF8_BOM) {
        Some(rest) => {
            out.extend_from_slice(UTF8_BOM);
            rest
        }
        None => text,
    };
    let mut inside = false;
    let mut at = None;
    for line in body.split_inclusive(|&b| b == b'\n') {
        let bare = line.trim_ascii_end();
        if !inside && bare == BEGIN {
            inside = true;
            at.get_or_insert(out.len());
        } else if inside && bare == END {
            inside = false;
        } else if !inside {
            out.extend_from_slice(line);
        }
    }
    if inside {
        return Err(format!(
            "a `{}` line has no `{}` line after it, so where the block ends is unclear; \
             nothing was changed: put the end line back, or remove the block by hand",
            String::from_utf8_lossy(BEGIN),
            String::from_utf8_lossy(END)
        ));
    }
    if let Some(b) = block {
        let b = if crlf {
            b.replace('\n', "\r\n")
        } else {
            b.to_string()
        };
        let nl: &[u8] = if crlf { b"\r\n" } else { b"\n" };
        match at {
            Some(i) => {
                out.splice(i..i, b.bytes());
            }
            None => {
                let body = out.strip_prefix(UTF8_BOM).unwrap_or(&out);
                if !body.is_empty() {
                    if !out.ends_with(b"\n") {
                        out.extend_from_slice(nl);
                    }
                    out.extend_from_slice(nl);
                }
                out.extend_from_slice(b.as_bytes());
            }
        }
    } else if at == Some(out.len()) {
        // The blank line `--install` put before a block at the end goes with it.
        if out.ends_with(b"\r\n\r\n") {
            out.truncate(out.len() - 2);
        } else if out.ends_with(b"\n\n") {
            out.truncate(out.len() - 1);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(shell: &str) -> String {
        block(shell, "dz", "dizzy")
    }

    fn ed(text: &[u8], block: Option<&str>, crlf: bool) -> Vec<u8> {
        edit(text, block, crlf).unwrap()
    }

    #[test]
    fn install_appends_once_and_uninstall_restores_the_file() {
        let start = b"alias ll='ls -l'\nexport X=1".to_vec();
        let one = ed(&start, Some(&b("bash")), false);
        assert!(one.starts_with(b"alias ll='ls -l'\nexport X=1\n\n# >>> dizzy-spell >>>\n"));
        assert_eq!(ed(&one, Some(&b("bash")), false), one, "twice is once");
        let back = ed(&one, None, false);
        assert_eq!(back, b"alias ll='ls -l'\nexport X=1\n");
    }

    #[test]
    fn a_changed_block_is_replaced_where_it_stands() {
        let file = format!("a\n{}b\n", block("bash", "z", "dizzy"));
        let new = ed(file.as_bytes(), Some(&b("bash")), false);
        assert_eq!(
            String::from_utf8(new).unwrap(),
            format!("a\n{}b\n", b("bash"))
        );
    }

    #[test]
    fn a_begin_line_with_no_end_line_changes_nothing() {
        let start = b"a\n# >>> dizzy-spell >>>\nmy own line\nb\n";
        let err = edit(start, None, false).unwrap_err();
        assert!(err.contains("nothing was changed"), "{err}");
        assert!(edit(start, Some(&b("bash")), false).is_err());
        // A whole block before it does not make it whole.
        let two = format!("{}x\n# >>> dizzy-spell >>>\ny\n", b("bash"));
        assert!(edit(two.as_bytes(), None, false).is_err());
        // An end line on its own is the user's line, left where it is.
        let stray = b"a\n# <<< dizzy-spell <<<\n";
        assert_eq!(ed(stray, None, false), stray);
    }

    #[test]
    fn a_crlf_profile_keeps_crlf_and_its_other_bytes() {
        // Windows PowerShell 5.1 profiles are often in the ANSI code page: 0xE9 is not UTF-8.
        let start = b"\xef\xbb\xbf$x = '\xe9'\r\n".to_vec();
        let crlf = block_crlf(&start, true, false);
        assert!(crlf);
        let one = ed(&start, Some(&b("powershell")), crlf);
        assert!(one.starts_with(b"\xef\xbb\xbf$x = '\xe9'\r\n\r\n# >>> dizzy-spell >>>\r\n"));
        assert!(!one.windows(2).any(|w| w[1] == b'\n' && w[0] != b'\r'));
        assert_eq!(ed(&one, None, crlf), start);
    }

    #[test]
    fn only_the_powershell_block_follows_the_files_line_ends() {
        // Git Bash reads a `\r` before the `\n` as part of the command.
        for shell in ["bash", "zsh", "fish"] {
            assert!(!block_crlf(b"a\r\n", false, true), "{shell}");
            let new = ed(b"a\r\n", Some(&b(shell)), false);
            assert!(new.starts_with(b"a\r\n\n# >>>"), "{shell}");
            assert!(!new[3..].windows(2).any(|w| w == b"\r\n"), "{shell}");
            assert_eq!(ed(&new, None, false), b"a\r\n", "{shell}");
        }
        assert!(block_crlf(b"", true, true));
        assert!(block_crlf(UTF8_BOM, true, true));
        assert!(!block_crlf(b"", true, false));
        assert!(!block_crlf(b"a\n", true, true));
        assert!(!block_crlf(b"", false, true));
    }

    #[test]
    fn a_new_file_gets_the_blocks_line_ends() {
        assert!(ed(b"", Some(&b("powershell")), true).ends_with(b"<<<\r\n"));
        assert!(ed(b"", Some(&b("bash")), false).ends_with(b"<<<\n"));
        assert_eq!(ed(b"", None, false), b"");
        // A file holding only a byte order mark gets no blank line before the block.
        let bom = ed(UTF8_BOM, Some(&b("powershell")), true);
        assert!(bom.starts_with(b"\xef\xbb\xbf# >>> dizzy-spell >>>\r\n"));
    }

    #[test]
    fn each_block_runs_init_only_when_the_program_is_there() {
        assert!(b("bash").contains(
            "if command -v dizzy >/dev/null 2>&1; then\n    eval \"$(dizzy init bash --cmd dz)\"\nfi"
        ));
        assert!(b("zsh").contains("dizzy init zsh --cmd dz"));
        assert!(b("fish").contains("if type -q dizzy\n    dizzy init fish --cmd dz | source\nend"));
        assert!(block("fish", "dz", "'/x/dizzy'").contains("if test -x '/x/dizzy'"));
        assert!(b("powershell").contains("Get-Command dizzy -ErrorAction SilentlyContinue"));
        assert!(b("powershell").contains("(& dizzy init powershell --cmd dz | Out-String)"));
    }

    #[test]
    fn the_powershell_block_is_ascii_whatever_the_path() {
        let prog = crate::jump::quote_for("powershell", r"C:\Users\José\dizzy.exe");
        let block = block("powershell", "dz", &prog);
        assert!(block.is_ascii(), "{block}");
    }

    #[test]
    fn files_round_trip_on_disk() {
        let dir = testkit::TempDir::new();
        let f = dir.join("sub").join(".bashrc");
        assert!(write_block(&f, Some(&b("bash")), "bash").unwrap());
        assert!(!write_block(&f, Some(&b("bash")), "bash").unwrap());
        assert!(write_block(&f, None, "bash").unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), b"");
        assert!(!write_block(&dir.join("none"), None, "bash").unwrap());
    }

    #[test]
    fn a_broken_block_on_disk_is_left_as_it_was() {
        let dir = testkit::TempDir::new();
        let f = dir.join(".bashrc");
        let start = b"a\n# >>> dizzy-spell >>>\nmine\n";
        std::fs::write(&f, start).unwrap();
        for block in [Some(b("bash")), None] {
            let err = write_block(&f, block.as_deref(), "bash").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(std::fs::read(&f).unwrap(), start);
        }
    }

    #[test]
    fn a_new_powershell_profile_starts_with_a_byte_order_mark() {
        // Windows PowerShell 5.1 reads a .ps1 without one in the ANSI code page.
        let dir = testkit::TempDir::new();
        let f = dir.join("profile.ps1");
        assert!(write_block(&f, Some(&b("powershell")), "powershell").unwrap());
        let new = std::fs::read(&f).unwrap();
        assert!(new.starts_with(b"\xef\xbb\xbf# >>> dizzy-spell >>>"));
        assert!(!write_block(&f, Some(&b("powershell")), "powershell").unwrap());
        // An existing profile without one gets none: its bytes may be in the ANSI code page.
        let g = dir.join("old.ps1");
        std::fs::write(&g, b"$x = '\xe9'\n").unwrap();
        assert!(write_block(&g, Some(&b("powershell")), "powershell").unwrap());
        assert!(std::fs::read(&g)
            .unwrap()
            .starts_with(b"$x = '\xe9'\n\n# >>>"));
    }

    #[test]
    fn a_utf16_profile_is_edited_as_utf16() {
        let utf16 = |s: &str| encode_utf16(s.as_bytes());
        let dir = testkit::TempDir::new();
        let f = dir.join("profile.ps1");
        let start = utf16("$x = 'é'\r\n");
        std::fs::write(&f, &start).unwrap();
        assert!(write_block(&f, Some(&b("powershell")), "powershell").unwrap());
        let expect = format!("$x = 'é'\r\n\r\n{}", b("powershell").replace('\n', "\r\n"));
        assert_eq!(std::fs::read(&f).unwrap(), utf16(&expect));
        assert!(write_block(&f, None, "powershell").unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), start);
        std::fs::write(&f, b"\xfe\xff\x00a").unwrap();
        assert!(write_block(&f, None, "powershell").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_profile_stays_a_link_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = testkit::TempDir::new();
        let real = dir.join("dotfiles").join("bashrc");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "x\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.join(".bashrc");
        std::os::unix::fs::symlink("dotfiles/bashrc", &link).unwrap();

        assert!(write_block(&link, Some(&b("bash")), "bash").unwrap());
        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert!(meta.file_type().is_symlink(), "the link is still a link");
        let text = std::fs::read(&real).unwrap();
        assert!(text.starts_with(b"x\n\n# >>> dizzy-spell >>>"));
        let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(write_block(&link, None, "bash").unwrap());
        assert_eq!(std::fs::read(&real).unwrap(), b"x\n");

        // A link to a file not there yet: the file is made where the link points.
        let dangling = dir.join(".zshrc");
        std::os::unix::fs::symlink("dotfiles/zshrc", &dangling).unwrap();
        assert!(write_block(&dangling, Some(&b("zsh")), "zsh").unwrap());
        assert!(std::fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(dir.join("dotfiles").join("zshrc").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_profile_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = testkit::TempDir::new();
        let f = dir.join(".bashrc");
        std::fs::write(&f, "x\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
        let err = write_block(&f, Some(&b("bash")), "bash").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&f).unwrap(), b"x\n");
    }

    #[test]
    fn powershells_answer_is_read_as_utf8_and_its_policy_decides() {
        // `[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(...))` of
        // "C:\Users\José\Documents\WindowsPowerShell\Microsoft.PowerShell_profile.ps1\nRestricted".
        let answer = b"QzpcVXNlcnNcSm9zw6lcRG9jdW1lbnRzXFdpbmRvd3NQb3dlclNoZWxsXE1pY3Jvc29mdC5Qb3dlclNoZWxsX3Byb2ZpbGUucHMxClJlc3RyaWN0ZWQ=\r\n";
        let (path, policy) = parse_profile_answer(answer).unwrap();
        assert_eq!(
            path,
            PathBuf::from(
                r"C:\Users\José\Documents\WindowsPowerShell\Microsoft.PowerShell_profile.ps1"
            )
        );
        assert_eq!(policy, "Restricted");
        let why = policy_blocks(&policy).unwrap();
        assert!(
            why.contains("Set-ExecutionPolicy -Scope CurrentUser RemoteSigned"),
            "{why}"
        );
        assert!(policy_blocks("AllSigned").is_some());
        assert!(policy_blocks("Undefined").is_some());
        for ok in ["RemoteSigned", "Unrestricted", "Bypass"] {
            assert!(policy_blocks(ok).is_none(), "{ok}");
        }
        assert!(parse_profile_answer(b"not base64!").is_none());
        assert!(parse_profile_answer(b"").is_none());
    }

    #[test]
    fn base64_decodes_every_tail_length() {
        assert_eq!(base64_decode(b"").unwrap(), b"");
        assert_eq!(base64_decode(b"YQ==").unwrap(), b"a");
        assert_eq!(base64_decode(b"YWI=").unwrap(), b"ab");
        assert_eq!(base64_decode(b"YWJj").unwrap(), b"abc");
        assert_eq!(base64_decode(b"YWJjZA").unwrap(), b"abcd");
        assert!(base64_decode(b"YWJjZ").is_none());
        assert!(base64_decode(b"YW-j").is_none());
    }
}
