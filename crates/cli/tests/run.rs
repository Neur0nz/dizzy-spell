//! The program itself: what it prints, where, and how it ends.
#![cfg(unix)]

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A home folder of its own.
struct Home(testkit::TempDir);

impl Home {
    fn new() -> Home {
        Home(testkit::TempDir::new())
    }

    fn run<S: AsRef<OsStr>>(&self, args: &[S]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dizzy"))
            .args(args)
            .env_clear()
            .env("HOME", self.0.path())
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// `path`, then `end`.
fn row(path: &Path, end: u8) -> Vec<u8> {
    let mut b = path.as_os_str().as_bytes().to_vec();
    b.push(end);
    b
}

#[test]
fn names_that_are_not_unicode_come_out_as_they_are() {
    let home = Home::new();
    let dir = home.0.join(OsString::from_vec(b"caf\xe9".to_vec()));
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("two\nlines.txt");
    std::fs::write(&file, "x").unwrap();
    let o = home.run(&["--walk", "-0", "two"]);
    assert_eq!((o.stdout, o.stderr), (row(&file, 0), Vec::new()));
    // The jump: from the index first, then from the history the hook keeps.
    for scored in [false, true] {
        let o = home.run(&["z", "caf"]);
        assert_eq!(o.stdout, row(&dir, b'\n'), "{}", err(&o));
        let o = home.run(&["z", "-l", "caf"]);
        assert_eq!(o.stdout.starts_with(b"      -"), !scored);
        let o = home.run(&[OsStr::new("add"), OsStr::new("--"), dir.as_os_str()]);
        assert!(o.status.success() && o.stderr.is_empty(), "{}", err(&o));
    }
    let o = home.run(&["z", "nothing-like-it"]);
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn a_list_cut_short_says_so_beside_its_rows() {
    let home = Home::new();
    for i in 0..120 {
        std::fs::write(home.0.join(format!("report-{i}")), "x").unwrap();
    }
    let lines = |o: &Output| o.stdout.iter().filter(|&&b| b == b'\n').count();
    let o = home.run(&["--walk", "report"]);
    assert_eq!(lines(&o), 100);
    assert_eq!(err(&o), "dizzy: showing 100 of 120; -n 0 for all\n");
    for (n, want) in [("0", 120), ("7", 7)] {
        let o = home.run(&["--walk", "-n", n, "report"]);
        assert_eq!((lines(&o), err(&o)), (want, String::new()));
    }
    let o = home.run(&["--walk", "report-11"]);
    assert_eq!((lines(&o), err(&o)), (11, String::new()));
    let o = home.run(&["--walk", "-c", "report"]);
    assert_eq!((&o.stdout[..], err(&o)), (&b"120\n"[..], String::new()));
    let o = home.run(&["--walk", "owner:me"]);
    assert_eq!((o.status.code(), lines(&o)), (Some(2), 0));
}

#[test]
fn a_mark_that_is_not_kept_is_an_error() {
    let home = Home::new();
    let file = home.0.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    let o = home.run(&["usage", "home", "a.txt"]);
    let said = format!("pinned to the first view: {}\n", file.display());
    assert_eq!((&o.stdout[..], err(&o)), (said.as_bytes(), String::new()));
    let o = home.run(&["usage", "pin", "b.txt", "bee"]);
    assert!(o.status.success() && err(&o).contains("nothing is there now"));
    // The history's file cannot be written: its place is taken by a folder.
    let o = home.run(&["usage", "file"]);
    let kept = PathBuf::from(OsStr::from_bytes(o.stdout.trim_ascii_end()));
    std::fs::remove_file(&kept).unwrap();
    std::fs::create_dir(&kept).unwrap();
    for args in [
        &["usage", "home", "a.txt"][..],
        &["usage", "lower", "a.txt"],
        &["usage", "pin", "a.txt", "ay"],
    ] {
        let o = home.run(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(o.stdout.is_empty() && !o.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn help_goes_to_standard_output_and_a_mistake_does_not() {
    let home = Home::new();
    let o = home.run(&["--help"]);
    assert!(o.status.success() && o.stderr.is_empty() && o.stdout.len() > 500);
    let o = home.run(&["--cuont", "x"]);
    assert_eq!((o.status.code(), o.stdout.len()), (Some(2), 0));
    assert!(err(&o).contains("no option --cuont"));
}

/// Versions up to 0.4 kept the settings beside the index, in the data folder.
#[test]
fn settings_beside_the_index_move_to_the_settings_folder() {
    let home = Home::new();
    let at = |p: &str| home.0.join(p);
    for f in ["a/report.txt", "a/private/report.txt", "b/report.txt"] {
        std::fs::create_dir_all(at(f).parent().unwrap()).unwrap();
        std::fs::write(at(f), b"x").unwrap();
    }
    let places = |index: &str| {
        format!(
            "places = 2\nindex = {}\nleave_out = {}\n",
            at(index).display(),
            at("a/private").display()
        )
    };
    let (old, new) = (at(".local/share/dizzy-spell"), at(".config/dizzy-spell"));
    let kept = [
        ("indexing.conf", places("a")),
        (
            "memory.conf",
            "memory_limit_mb = 512\nprofile = full\n".into(),
        ),
    ];
    std::fs::create_dir_all(&old).unwrap();
    for (name, text) in &kept {
        std::fs::write(old.join(name), text).unwrap();
    }

    let o = home.run(&["report"]);
    assert_eq!(o.stdout, row(&at("a/report.txt"), b'\n'), "{}", err(&o));
    for (name, text) in &kept {
        for dir in [&old, &new] {
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), *text);
        }
    }

    // From then on the ones in the settings folder count.
    std::fs::write(new.join("indexing.conf"), places("b")).unwrap();
    let o = home.run(&["report"]);
    assert_eq!(o.stdout, row(&at("b/report.txt"), b'\n'), "{}", err(&o));
}

/// What an interactive bash prints for `lines`, with `dizzy init bash` set up after `before`.
fn bash(home: &Home, before: &str, lines: &str) -> String {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    let dizzy = env!("CARGO_BIN_EXE_dizzy");
    let mut shell = Command::new("bash");
    // An interactive shell takes hold of the terminal it finds, and stops all of its group when
    // another has it. In a session of its own it finds none.
    // SAFETY: `setsid` may be called between fork and exec, and touches no memory.
    unsafe {
        shell.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut shell = shell
        .args(["--norc", "--noprofile", "-i"])
        .env_clear()
        .env("HOME", home.0.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(&home.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let script = format!("{before}\neval \"$('{dizzy}' init bash)\"\n{lines}\nexit\n");
    let mut stdin = shell.stdin.take().unwrap();
    stdin.write_all(script.as_bytes()).unwrap();
    drop(stdin);
    String::from_utf8(shell.wait_with_output().unwrap().stdout).unwrap()
}

/// Alt+G in the terminal interface leaves the folder in the file that `DIZZY_GO` names.
#[test]
fn bash_goes_where_alt_g_says_before_the_next_prompt() {
    let home = Home::new();
    let dir = home.0.join("some where/it's mine");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(home.0.join("some where/a.txt"), "x").unwrap();
    let said = bash(
        &home,
        "PROMPT_COMMAND='echo \"was $?\"'",
        "mkdir -p \"${DIZZY_GO%/*}\"\nprintf %s \"$HOME/some where/it's mine\" >\"$DIZZY_GO\"; (exit 3)\n\
         echo \"at $PWD\"\ncd ..\necho \"at $PWD\"; ls \"$DIZZY_GO\" || echo gone",
    );
    let at: Vec<_> = said.lines().filter_map(|l| l.strip_prefix("at ")).collect();
    let up = dir.parent().unwrap();
    assert_eq!(at, [dir.to_str().unwrap(), up.to_str().unwrap()], "{said}");
    assert!(said.contains("was 3") && said.contains("gone"), "{said}");
}

/// Many prompts show whether the last command failed, and read that in `PROMPT_COMMAND`, after
/// the hook.
#[test]
fn the_bash_hook_leaves_the_last_commands_status_to_the_prompt() {
    let home = Home::new();
    std::fs::create_dir(home.0.join("d")).unwrap();
    let said = bash(
        &home,
        "PROMPT_COMMAND='echo \"was $?\"'",
        "(exit 3)\ntrue\ncd d; (exit 4)",
    );
    let was: Vec<_> = said.lines().filter(|l| l.starts_with("was")).collect();
    assert_eq!(was[was.len() - 3..], ["was 3", "was 0", "was 4"], "{said}");
}

#[test]
fn bash_jumps_to_a_folder_and_back_and_records_it() {
    let home = Home::new();
    let dir = home.0.join("some where/it's mine");
    std::fs::create_dir_all(&dir).unwrap();
    let said = bash(
        &home,
        "",
        "dz its nothing\ndz mine\necho \"at $PWD\"\ndz -\necho \"at $PWD\"\ndz where mine\n\
         echo \"at $PWD\"",
    );
    let at: Vec<_> = said.lines().filter_map(|l| l.strip_prefix("at ")).collect();
    let (dir, start) = (dir.to_str().unwrap(), home.0.to_str().unwrap());
    assert_eq!(at, [dir, start, dir], "{said}");
    // The hook records in the background.
    let began = std::time::Instant::now();
    loop {
        let o = home.run(&["usage"]);
        if String::from_utf8_lossy(&o.stdout).contains(dir) {
            break;
        }
        assert!(began.elapsed().as_secs() < 20, "not recorded: {}", err(&o));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// What `args` print, without error.
fn says(home: &Home, args: &[&str]) -> String {
    let o = home.run(args);
    assert!(o.status.success(), "{args:?}: {}", err(&o));
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn the_history_is_told_and_changed_from_the_command_line() {
    let home = Home::new();
    for f in ["docs/plan.txt", "docs/notes.txt", "music/song.ogg"] {
        std::fs::create_dir_all(home.0.join(f).parent().unwrap()).unwrap();
        std::fs::write(home.0.join(f), "x").unwrap();
    }
    let at = |p: &str| home.0.join(p).to_str().unwrap().to_string();
    let list = |args: &[&str]| says(&home, args);
    assert_eq!(list(&["usage"]), "");
    says(&home, &["add", "docs"]);
    says(&home, &["add", "docs"]);
    says(&home, &["add", "music"]);
    let said = list(&["usage"]);
    assert_eq!(said.lines().count(), 2, "{said}");
    let first = said.lines().next().unwrap();
    assert!(
        first.ends_with(&at("docs")) && first.contains(" 2 "),
        "{said}"
    );
    assert_eq!(list(&["usage", "-n", "1"]), format!("{first}\n"));
    // Home itself is where every shell starts.
    says(&home, &["add", "."]);
    assert_eq!(list(&["usage"]).lines().count(), 2);

    says(&home, &["usage", "pin", "docs/plan.txt", "my", "pl"]);
    says(&home, &["usage", "home", "docs/plan.txt"]);
    says(&home, &["usage", "lower", "music"]);
    let said = list(&["usage", "list"]);
    let line = |p: &str| {
        let of = said.lines().find(|l| l.contains(p));
        of.unwrap_or_else(|| panic!("{p} in {said}"))
    };
    assert!(line("plan.txt").ends_with("[home, pin:my pl]"), "{said}");
    assert!(line("music").ends_with("[lowered]"), "{said}");
    let suggested = list(&["usage", "suggest"]);
    assert!(suggested.contains(&at("docs/plan.txt")), "{suggested}");
    assert!(!suggested.contains(&at("music")), "{suggested}");
    says(&home, &["usage", "unpin", "docs/plan.txt", "my", "pl"]);
    says(&home, &["usage", "unhome", "docs/plan.txt"]);
    says(&home, &["usage", "unlower", "music"]);
    assert!(!list(&["usage"]).contains('['));

    says(&home, &["usage", "pin", "docs/notes.txt", "no"]);
    let top = list(&["usage", "top", "no"]);
    assert!(
        top.lines().next().unwrap().ends_with(&at("docs/notes.txt")),
        "{top}"
    );
    assert!(says(&home, &["usage", "replay"]).starts_with("3 uses replayed"));

    // Forgetting a folder forgets what is in it.
    assert!(says(&home, &["usage", "forget", "docs"]).starts_with("forgot "));
    let said = list(&["usage"]);
    assert!(
        !said.contains("docs") && said.contains(&at("music")),
        "{said}"
    );
    assert_eq!(home.run(&["usage", "clear"]).status.code(), Some(2));
    assert_ne!(list(&["usage"]), "");
    says(&home, &["usage", "clear", "--yes"]);
    assert_eq!(list(&["usage"]), "");
}

#[test]
fn what_other_programs_kept_is_taken_over() {
    let home = Home::new();
    let recent = home.0.join(".local/share/recently-used.xbel");
    std::fs::create_dir_all(recent.parent().unwrap()).unwrap();
    std::fs::write(home.0.join("a b.txt"), "x").unwrap();
    let bookmark = |name: &str| {
        format!(
            "<bookmark href=\"file://{}/{name}\" modified=\"2026-12-01T10:00:00Z\"></bookmark>",
            home.0.to_str().unwrap()
        )
    };
    std::fs::write(&recent, bookmark("a%20b.txt") + &bookmark("gone")).unwrap();
    assert_eq!(
        says(&home, &["import", "recent"]),
        "imported 1 entries (1 more no longer exist)\n"
    );
    assert!(says(&home, &["usage"]).contains("a b.txt"));
}

#[test]
fn the_shells_startup_files_are_set_up_and_put_back() {
    let home = Home::new();
    let rc = home.0.join(".bashrc");
    std::fs::write(&rc, "alias ll='ls -l'\n").unwrap();
    let said = says(&home, &["init", "--install"]);
    assert!(
        said.starts_with(&format!("added to {}", rc.display())),
        "{said}"
    );
    let with = std::fs::read_to_string(&rc).unwrap();
    assert!(with.starts_with("alias ll='ls -l'\n") && with.contains("init bash --cmd dz"));
    assert!(says(&home, &["init", "--install", "bash"]).starts_with("already in"));
    assert_eq!(std::fs::read_to_string(&rc).unwrap(), with);
    says(&home, &["init", "--uninstall"]);
    assert_eq!(std::fs::read_to_string(&rc).unwrap(), "alias ll='ls -l'\n");
    assert!(says(&home, &["init", "--uninstall", "bash"]).starts_with("not in"));
}

/// Run `dizzy` with `args` in a terminal of its own of 80 columns.
fn typed(home: &Home, args: &[&OsStr], steps: &[(&str, &str)]) -> (Output, String) {
    typed_in(80, home, args, steps)
}

/// Run `dizzy` with `args` in a terminal of `columns`, its output taken as `$(dizzy)` does. Each
/// step is a word to wait for on the screen, then the keys to press. The editor is the shell
/// script `editor` in `home`. What it printed, and what it drew.
fn typed_in(
    columns: u16,
    home: &Home,
    args: &[&OsStr],
    steps: &[(&str, &str)],
) -> (Output, String) {
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::ptr::{null, null_mut};
    let (mut ours, mut its) = (0, 0);
    let size = libc::winsize {
        ws_row: 12,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: both ends are written to live integers, and each is owned by one file from here.
    let (mut ours, its) = unsafe {
        let made = libc::openpty(&mut ours, &mut its, null_mut(), null(), &size);
        assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
        // Not to the programs of other tests, which would keep it open.
        libc::fcntl(ours, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(its, libc::F_SETFD, libc::FD_CLOEXEC);
        (
            std::fs::File::from_raw_fd(ours),
            std::fs::File::from_raw_fd(its),
        )
    };
    let mut run = Command::new(env!("CARGO_BIN_EXE_dizzy"));
    run.args(args)
        .env_clear()
        .env("HOME", home.0.path())
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("EDITOR", ". ./editor")
        .current_dir(&home.0)
        .stdin(its.try_clone().unwrap())
        .stderr(its)
        .stdout(Stdio::piped());
    // The terminal of its session, as a shell's is, which it asks for the size.
    // SAFETY: two system calls, which may be made between fork and exec.
    unsafe {
        run.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => match libc::ioctl(0, libc::TIOCSCTTY, 0) {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            },
        });
    }
    let child = run.spawn().unwrap();
    // It holds the other end, which must close for the reading to end.
    drop(run);
    let mut drawn = Vec::new();
    for (seen, keys) in steps {
        let from = drawn.len();
        while !String::from_utf8_lossy(&drawn[from..]).contains(seen) {
            let mut fd = libc::pollfd {
                fd: ours.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one live entry, and a file that is open.
            let came = unsafe { libc::poll(&mut fd, 1, 30_000) };
            assert_eq!(came, 1, "{seen} never showed: {drawn:?}");
            let mut some = [0; 4096];
            let n = ours.read(&mut some).unwrap();
            drawn.extend_from_slice(&some[..n]);
        }
        ours.write_all(keys.as_bytes()).unwrap();
    }
    // Linux says EIO once the other end is closed.
    let _ = ours.read_to_end(&mut drawn);
    let out = child.wait_with_output().unwrap();
    (out, String::from_utf8_lossy(&drawn).into_owned())
}

#[test]
fn the_picker_draws_on_the_terminal_and_prints_the_path() {
    let home = Home::new();
    let dir = home.0.join("files");
    std::fs::create_dir(&dir).unwrap();
    for name in ["report.txt", "other.txt"] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    let args = ["-i", "-r"].map(OsStr::new);
    let args = [&args[..], &[dir.as_os_str()]].concat();
    // Before it takes the terminal over, the system reads the keys as lines. Enter comes before the folders are read, and waits for them.
    let (o, drawn) = typed(&home, &args, &[(TAKEN, "repo\r")]);
    assert_eq!(o.stdout, row(&dir.join("report.txt"), b'\n'), "{drawn}");
    assert!(o.status.success());
    // The terminal is given back.
    assert!(drawn.contains(GIVEN));

    // Now from what the window saved, which has a file that is gone from the disk.
    let save = home.0.join(".local/share/dizzy-spell/index");
    let window = engine::Engine::saved(vec![dir.clone()], save);
    window.index_now();
    window.shutdown();
    std::fs::remove_file(dir.join("other.txt")).unwrap();
    let steps = [("names", "other\r"), ("result", "\x03")];
    let (o, _) = typed(&home, &args, &steps);
    assert_eq!((o.status.code(), &o.stdout[..]), (Some(1), &b""[..]));
}

/// What the terminal is sent as it is taken over, and as it is given back.
const TAKEN: &str = "\x1b[?1049h";
const GIVEN: &str = "\x1b[?1049l";

/// A folder with one file, `editor` as the script, and the arguments that search it.
fn one_file(home: &Home, editor: &str) -> (PathBuf, Vec<OsString>) {
    let dir = home.0.join("files");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("report.txt"), "x").unwrap();
    std::fs::write(home.0.join("editor"), editor).unwrap();
    let args = vec!["-i".into(), "-r".into(), dir.clone().into()];
    (dir.join("report.txt"), args)
}

#[test]
fn the_editor_gets_the_terminal_and_the_picker_goes_on_after_it() {
    let home = Home::new();
    let (file, args) = one_file(&home, "echo \"edited $1\"");
    let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
    let steps = [(TAKEN, "repo"), ("result", "\x1be"), (TAKEN, "\r")];
    let (o, drawn) = typed(&home, &args, &steps);
    assert_eq!(o.stdout, row(&file, b'\n'), "{drawn}");
    assert!(o.status.success());
    let said = format!("edited {}", file.display());
    assert!(drawn.contains(&said), "{drawn}");
}

#[test]
fn a_document_shows_beside_the_list_read_by_the_helper() {
    let home = Home::new();
    let (_, args) = one_file(&home, "");
    // In place of the letter there is its number, which only the reader of documents turns back.
    let page = "<p>spelled&#111;ut</p>";
    std::fs::write(home.0.join("files/page.html"), page).unwrap();
    let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
    let steps = [(TAKEN, "page"), ("spelledout", "\x03")];
    let (o, drawn) = typed_in(120, &home, &args, &steps);
    assert_eq!(o.status.code(), Some(1), "{drawn}");
}

#[test]
fn a_path_copied_just_before_leaving_reaches_the_terminal() {
    let home = Home::new();
    let (_, args) = one_file(&home, "");
    let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
    // Alt+C and Ctrl+C. There is no desktop here, and so no clipboard but the terminal's.
    let (_, drawn) = typed(&home, &args, &[(TAKEN, "repo"), ("result", "\x1bc\x03")]);
    assert!(drawn.contains("\x1b]52;c;"), "{drawn}");
}

#[test]
fn a_signal_to_end_gives_the_terminal_back() {
    use std::os::unix::process::ExitStatusExt;
    let home = Home::new();
    // It ends at once, and the signal comes when the interface shows again.
    let (_, args) = one_file(&home, "(sleep 0.3; kill -TERM $PPID) &");
    let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
    let (o, drawn) = typed(&home, &args, &[(TAKEN, "repo"), ("result", "\x1be")]);
    assert_eq!(o.status.signal(), Some(libc::SIGTERM));
    assert!(drawn.rfind(GIVEN) > drawn.rfind(TAKEN), "{drawn}");
}

#[test]
fn without_a_terminal_there_is_the_help() {
    let o = Home::new().run::<&str>(&[]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("what to search for?"));
}
