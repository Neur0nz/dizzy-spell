//! The right-click menu's deeds on a Linux desktop, through the freedesktop D-Bus services
//! every desktop offers (the portal, `FileManager1`) and the terminal the person has.

use std::collections::HashMap;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, MessageIterator};
use zbus::{message, MatchRule};

use crate::pictures::freedesktop::{bus, uri};

/// The desktop portal's `OpenURI.OpenFile` with `ask`: its app chooser, then the app.
/// Works in a sandbox too, and on GNOME, KDE and the rest alike. Returns once the chooser is
/// answered.
pub fn open_with(path: &Path) -> Result<(), String> {
    let bus = Connection::session().map_err(|e| format!("No desktop session bus: {e}"))?;
    choose_app(&bus, path)
}

/// `open_with` on `bus`, a connection made for this one request: the portal closes the chooser
/// when the connection that asked for it goes, and every `Response` that comes is this one's.
fn choose_app(bus: &Connection, path: &Path) -> Result<(), String> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::OpenOptionsExt;
    // O_PATH: a handle that names the file without opening it for reading, so a named pipe
    // does not block and a file the person cannot read still gets the chooser.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
        .map_err(|e| e.to_string())?;
    let none = |e: zbus::Error| format!("The desktop has no app chooser: {e}");
    let answer = MatchRule::builder()
        .msg_type(message::Type::Signal)
        .interface("org.freedesktop.portal.Request")
        .and_then(|r| r.member("Response"))
        .map_err(none)?
        .build();
    // Listening before asking: the answer may come at once.
    let mut answers = MessageIterator::for_match_rule(answer, bus, None).map_err(none)?;
    let fd = zbus::zvariant::Fd::from(file.as_fd());
    let options = HashMap::from([("ask", zbus::zvariant::Value::from(true))]);
    bus.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.OpenURI"),
        "OpenFile",
        &("", fd, options),
    )
    .map_err(none)?;
    let lost = || "The app chooser went away".to_string();
    let answer = answers.next().ok_or_else(lost)?.map_err(none)?;
    let body = answer.body();
    let (code, _): (u32, HashMap<&str, zbus::zvariant::Value>) =
        body.deserialize().map_err(none)?;
    // 0: an app was picked. 1: the person cancelled.
    match code {
        0 | 1 => Ok(()),
        _ => Err("The desktop could not open the file with another app".into()),
    }
}

/// `org.freedesktop.FileManager1.ShowItemProperties`, which Nautilus, Dolphin, Nemo, Caja
/// and Thunar answer.
pub fn properties(path: &Path) -> Result<(), String> {
    bus()
        .ok_or("No desktop session bus")?
        .call_method(
            Some("org.freedesktop.FileManager1"),
            "/org/freedesktop/FileManager1",
            Some("org.freedesktop.FileManager1"),
            "ShowItemProperties",
            &(vec![uri(path)], ""),
        )
        .map(|_| ())
        .map_err(|e| format!("The file manager does not show properties: {e}"))
}

/// The terminals tried, in order, after `$TERMINAL`, each with how it is told the folder
/// (all are also started in it), and what comes before the program to run in it.
const TERMINALS: &[Terminal] = &[
    ("xdg-terminal-exec", &[], &[]),
    ("x-terminal-emulator", &[], &["-e"]),
    ("ptyxis", &["--new-window", "-d"], &["--"]),
    ("kgx", &["--working-directory"], &["--"]),
    ("gnome-terminal", &["--working-directory"], &["--"]),
    ("konsole", &["--workdir"], &["-e"]),
    ("xfce4-terminal", &["--working-directory"], &["-x"]),
    ("mate-terminal", &["--working-directory"], &["-x"]),
    ("tilix", &["--working-directory"], &["-x"]),
    ("kitty", &["--directory"], &[]),
    ("alacritty", &["--working-directory"], &["-e"]),
    ("wezterm", &["start", "--cwd"], &["--"]),
    ("foot", &["--working-directory"], &[]),
    ("xterm", &[], &["-e"]),
];

/// Runs the command `$1` in the shell `$0`, as if it were typed there, and leaves the shell open
/// after it: the shell reads the person's settings (`-i`), and Ctrl+C ends the command and not the
/// terminal with it.
const AND_STAY: &str = "trap : INT; \"$0\" -i -c \"$1\"; exec \"$0\"";

/// The shells that become the last command they are given, which ended by Ctrl+C would not give the
/// terminal back, and the shell that stays would find none. A `:` after it keeps them. (To others
/// it may be no command, and Nushell shows only what the last one gives.)
const BECOME_THE_LAST: [&str; 6] = ["bash", "zsh", "sh", "dash", "ash", "ksh"];

/// How long a terminal is watched after its start, for one that cannot run: those tried without a
/// display, or broken, gave up within 100 ms. The window that asked stays for as long.
const STARTS_WITHIN: Duration = Duration::from_millis(200);

/// The signals that a program ends itself with: `abort`, and GLib's way out.
const GIVES_UP: [i32; 2] = [libc::SIGABRT, libc::SIGTRAP];

/// The first terminal on `PATH`: `$TERMINAL` if it is set, then `TERMINALS`.
pub fn terminal(dir: &Path) -> Result<(), String> {
    start_terminal(dir, &[])
}

/// Run `command` in a terminal of its own, in the person's shell, and leave that open.
pub fn run_command(command: &str, dir: &Path) -> Result<(), String> {
    let shell = std::env::var("SHELL").ok();
    let shell = shell.filter(|s| Path::new(s).is_file());
    let shell = shell.as_deref().unwrap_or("/bin/sh");
    start_terminal(dir, &in_shell(shell, &kept(shell, command)))
}

/// `command` so that `shell` outlives it.
fn kept(shell: &str, command: &str) -> String {
    let name = Path::new(shell).file_name().and_then(|f| f.to_str());
    match name.is_some_and(|n| BECOME_THE_LAST.contains(&n)) {
        // (The first line may end in a `\`, which takes in the next.)
        true => format!("{command}\n\n:"),
        false => command.into(),
    }
}

fn in_shell<'a>(shell: &'a str, command: &'a str) -> [&'a str; 5] {
    ["/bin/sh", "-c", AND_STAY, shell, command]
}

/// A terminal of `TERMINALS`, or the person's own.
type Terminal<'a> = (&'a str, &'a [&'a str], &'a [&'a str]);

/// Start a terminal in `dir`, with `program` in it or the shell it always has.
fn start_terminal(dir: &Path, program: &[&str]) -> Result<(), String> {
    let own = std::env::var("TERMINAL").ok();
    let own = own.as_deref().filter(|t| !t.trim().is_empty());
    let own = own.map(|t| {
        let file = Path::new(t).file_name().and_then(|f| f.to_str());
        let known = TERMINALS.iter().find(|(name, ..)| Some(*name) == file);
        let (_, args, before) = known.copied().unwrap_or(("", &[], &["-e"]));
        (t, args, before)
    });
    start_first(own.iter().chain(TERMINALS), dir, program)
}

fn start_first<'a>(
    terminals: impl Iterator<Item = &'a Terminal<'a>>,
    dir: &Path,
    program: &[&str],
) -> Result<(), String> {
    let mut failed = Vec::new();
    for (name, args, before) in terminals {
        let Some(mut exe) = oskit::program(name) else {
            continue;
        };
        // Tilix puts the words it is given into one line, without the quotes they need, but
        // leaves a single one alone. (`x-terminal-emulator` may be it, by a script of Debian's.)
        let line = joined(program);
        let mut program = program;
        let single = [line.as_str()];
        if !program.is_empty() && is_tilix(&exe) {
            program = &single;
            exe = oskit::program("tilix").unwrap_or(exe);
        }
        let before = if is_tilix(&exe) { &["-x"] } else { *before };
        let mut c = Command::new(exe);
        c.args(*args);
        if !args.is_empty() {
            c.arg(dir);
        }
        if !program.is_empty() {
            c.args(before).args(program);
        }
        let started = c
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Ctrl+C in the terminal this app was started from is not for it.
            .process_group(0)
            .spawn();
        if let Some(mut child) = started.ok().and_then(running) {
            // Reap it when it ends, so it does not linger as a zombie.
            oskit::spawn("wait", move || child.wait());
            return Ok(());
        }
        failed.push(*name);
    }
    Err(match failed.as_slice() {
        [] => "No terminal found (set $TERMINAL)".into(),
        _ => format!("No terminal would start: {}", failed.join(", ")),
    })
}

/// The terminal just started, if it does run: it has not ended with an error by the time one that
/// cannot run has. (Some end at once and well, as another process has their windows. One ended by a
/// signal other than its own may have run the command, which must not run twice.)
fn running(mut child: Child) -> Option<Child> {
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(end)) => {
                let fine = end.success() || end.signal().is_some_and(|s| !GIVES_UP.contains(&s));
                return fine.then_some(child);
            }
            Ok(None) if began.elapsed() < STARTS_WITHIN => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => return Some(child),
        }
    }
}

fn is_tilix(exe: &Path) -> bool {
    let real = exe.canonicalize();
    let name = real.as_deref().unwrap_or(exe).file_name();
    name.is_some_and(|n| n.to_string_lossy().starts_with("tilix"))
}

/// The words of a command as one line of a shell, each in quotes.
fn joined(words: &[&str]) -> String {
    let quoted = words
        .iter()
        .map(|w| format!("'{}'", w.replace('\'', r"'\''")));
    quoted.collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::{BufRead, BufReader};
    use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue};

    const REQUEST: &str = "/org/freedesktop/portal/desktop/request/1";

    /// A portal whose chooser is answered with `code` a moment after it shows, if the app
    /// that asked is still there.
    struct Portal {
        code: u32,
    }

    #[zbus::interface(name = "org.freedesktop.portal.OpenURI")]
    impl Portal {
        fn open_file(
            &self,
            _parent: &str,
            _file: OwnedFd,
            _options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: message::Header<'_>,
            #[zbus(connection)] bus: &zbus::Connection,
        ) -> OwnedObjectPath {
            let (code, bus) = (self.code, Connection::from(bus.clone()));
            let app = header.sender().unwrap().to_owned();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let answer = (code, HashMap::<&str, OwnedValue>::new());
                let request = "org.freedesktop.portal.Request";
                let _ = bus.emit_signal(Some(app), REQUEST, request, "Response", &answer);
            });
            OwnedObjectPath::try_from(REQUEST).unwrap()
        }
    }

    /// A terminal that notes what it is told, and runs the program in itself with no keys to come.
    #[test]
    fn a_command_runs_as_typed_in_the_folder_and_leaves_a_shell() {
        use std::os::unix::fs::PermissionsExt;
        let dir = testkit::TempDir::new();
        let (fake, out, home) = (dir.join("fake"), dir.join("out"), dir.join("a home"));
        std::fs::create_dir(&home).unwrap();
        // The shell that stays is told from the one that runs the command by its arguments.
        let shell = dir.join("shell");
        let ends = format!("echo stays >> '{0}'; mv '{0}' '{0}.done'", out.display());
        let script = format!(
            "#!/bin/sh\n[ $# = 0 ] && {{ {ends}; exit; }}\n[ \"$1\" = -i ] && shift\nexec /bin/sh \"$@\"\n"
        );
        for (file, script) in [
            (&shell, script),
            (
                &fake,
                format!(
                    "#!/bin/sh\n[ \"$1 $2 $3\" = '--in {} -e' ] || exit 1\nshift 3\nexec \"$@\" > '{}' 2>&1\n",
                    home.display(),
                    out.display()
                ),
            ),
        ] {
            std::fs::write(file, script).unwrap();
            std::fs::set_permissions(file, PermissionsExt::from_mode(0o755)).unwrap();
        }
        let missing: Terminal = ("no-such-terminal", &[], &[]);
        let terminal: Terminal = (fake.to_str().unwrap(), &["--in"], &["-e"]);
        // Quotes, a `;` and a `$` stay as they are, and a command that fails ends nothing.
        let command = r#"pwd; X='a;b'; echo "$X" "it's"; false"#;
        let program = in_shell(shell.to_str().unwrap(), command);
        // One that is not there, and one that ends as it starts, are passed over.
        let broken: Terminal = ("false", &[], &[]);
        start_first([missing, broken, terminal].iter(), &home, &program).unwrap();
        let done = dir.join("out.done");
        let began = std::time::Instant::now();
        while !done.exists() && began.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let said = std::fs::read_to_string(done).unwrap();
        assert_eq!(said, format!("{}\na;b it's\nstays\n", home.display()));
        let none = start_first([missing].iter(), &home, &program);
        assert!(none.unwrap_err().contains("No terminal found"));
        let none = start_first([missing, broken].iter(), &home, &program);
        assert_eq!(none.unwrap_err(), "No terminal would start: false");
        // The one with its window in another process ends at once, and well.
        let elsewhere: Terminal = ("true", &[], &[]);
        assert_eq!(start_first([elsewhere].iter(), &home, &program), Ok(()));
    }

    #[test]
    fn a_shell_outlives_the_command() {
        assert_eq!(kept("/usr/bin/zsh", "ls"), "ls\n\n:");
        assert_eq!(kept("/usr/bin/nu", "ls"), "ls");
        // What is said after the command shows that the shell did not become it.
        for (command, said) in [("echo a", "a"), ("echo a\\", "a"), ("echo a # b", "a")] {
            let line = kept("/bin/sh", command).replace("\n:", "\necho b");
            let out = Command::new("/bin/sh").args(["-c", &line]).output();
            let out = String::from_utf8(out.unwrap().stdout).unwrap();
            assert_eq!(out, format!("{said}\nb\n"), "{command}");
        }
    }

    /// Tilix takes the line apart as a shell does.
    fn taken_apart(words: &[&str]) -> Vec<String> {
        let line = format!("printf '%s\\0' {}", joined(words));
        let out = Command::new("/bin/sh").args(["-c", &line]).output();
        let said = String::from_utf8(out.unwrap().stdout).unwrap();
        said.split_terminator('\0').map(String::from).collect()
    }

    #[test]
    fn a_line_for_tilix_has_the_same_words() {
        let words = ["/bin/sh", "-c", AND_STAY, "it's", r#"a\$HOME "b" ; 'c"#];
        assert_eq!(taken_apart(&words), words);
    }

    proptest! {
        #![proptest_config(testkit::config(100))]
        #[test]
        fn any_words_come_out_of_a_line_as_they_went_in(
            words in proptest::collection::vec("[a \\n'\"\\\\$`;&|<>(){}*?!#~é-]{0,12}", 1..6)
        ) {
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            prop_assert_eq!(taken_apart(&words), words);
        }
    }

    #[test]
    fn the_app_chooser_is_waited_for() {
        let daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn();
        let Ok(mut daemon) = daemon else {
            eprintln!("skipped: no dbus-daemon");
            return;
        };
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let on_bus = || zbus::blocking::connection::Builder::address(address.trim()).unwrap();
        for (code, fine) in [(0, true), (1, true), (2, false)] {
            let _portal = on_bus()
                .name("org.freedesktop.portal.Desktop")
                .unwrap()
                .serve_at("/org/freedesktop/portal/desktop", Portal { code })
                .unwrap()
                .build()
                .unwrap();
            let app = on_bus().build().unwrap();
            let asked = std::time::Instant::now();
            let got = choose_app(&app, Path::new("/"));
            assert_eq!(got.is_ok(), fine, "{got:?}");
            assert!(asked.elapsed().as_millis() >= 100, "before the answer");
        }
        daemon.kill().unwrap();
        let _ = daemon.wait();
    }

    /// A message as the bus sends it: its type, its flags, its header fields and a body of one
    /// string or none.
    fn message(kind: u8, flags: u8, fields: &[Vec<u8>], body: Option<&str>) -> Vec<u8> {
        let body = body.map(string).unwrap_or_default();
        let mut head = Vec::new();
        for field in fields {
            head.resize(head.len().next_multiple_of(8), 0);
            head.extend(field);
        }
        let mut m = vec![b'l', kind, flags, 1];
        for n in [body.len() as u32, 1, head.len() as u32] {
            m.extend(n.to_le_bytes());
        }
        m.extend(head);
        m.resize(m.len().next_multiple_of(8), 0);
        m.extend(body);
        m
    }

    fn string(s: &str) -> Vec<u8> {
        let mut b = (s.len() as u32).to_le_bytes().to_vec();
        b.extend(s.as_bytes());
        b.push(0);
        b
    }

    /// A header field: its code, and the signature and bytes of its value, which starts at a
    /// multiple of 4.
    fn field(code: u8, signature: &str, value: &[u8]) -> Vec<u8> {
        let mut f = vec![code, signature.len() as u8];
        f.extend(signature.as_bytes());
        f.push(0);
        f.resize(f.len().next_multiple_of(4), 0);
        f.extend(value);
        f
    }

    /// The bus's side of a connection: before it answers a call, but for the app's
    /// first (Hello), it sends `odd`.
    fn a_bus(mut end: std::os::unix::net::UnixStream, odd: &[u8]) -> std::io::Result<()> {
        use std::io::{Read, Write};
        let mut byte = [0];
        end.read_exact(&mut byte)?;
        loop {
            let mut line = Vec::new();
            while !line.ends_with(b"\r\n") {
                end.read_exact(&mut byte)?;
                line.push(byte[0]);
            }
            match &line[..5] {
                b"AUTH " => end.write_all(b"OK 0123456789abcdef0123456789abcdef\r\n")?,
                b"NEGOT" => end.write_all(b"AGREE_UNIX_FD\r\n")?,
                _ => break, // BEGIN
            }
        }
        let mut hello = true;
        loop {
            let mut head = [0; 16];
            end.read_exact(&mut head)?;
            let at = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
            let rest = at(12).next_multiple_of(8) + at(4);
            end.read_exact(&mut vec![0; rest as usize])?;
            if !std::mem::take(&mut hello) {
                end.write_all(odd)?;
            }
            let to = field(5, "u", &head[8..12]);
            end.write_all(&message(
                2,
                1,
                &[to, field(8, "g", b"\x01s\0")],
                Some(":1.7"),
            ))?;
        }
    }

    /// The change to zbus in vendor/ (RUSTSEC-2026-0724): with the published one, each of these
    /// messages ends the connection.
    #[test]
    fn header_fields_and_flags_nobody_knows_leave_the_bus_connected() {
        let signal = |flags: u8, odd: Option<Vec<u8>>| {
            let mut fields = Vec::from_iter(odd);
            fields.extend([
                field(1, "o", &string("/a")),
                field(2, "s", &string("a.b")),
                field(3, "s", &string("Odd")),
            ]);
            message(4, flags, &fields, None)
        };
        // Arrays in each other, the last one empty: of each, how many bytes it holds.
        let deep = format!("{}y", "a".repeat(32));
        let lengths: Vec<u8> = (0..32u32)
            .rev()
            .flat_map(|n| (4 * n).to_le_bytes())
            .collect();
        // With whether the app hears of it. It need not of the last two, which the bus lets by.
        for (what, odd, heard_of) in [
            ("a flag", signal(0x81, None), true),
            (
                "a string",
                signal(0, Some(field(10, "s", &string("x")))),
                true,
            ),
            (
                "a file descriptor that did not come",
                signal(0, Some(field(200, "h", &[7, 0, 0, 0]))),
                false,
            ),
            (
                "as many arrays in each other as may be",
                signal(0, Some(field(11, &deep, &lengths))),
                false,
            ),
        ] {
            let (ours, bus) = std::os::unix::net::UnixStream::pair().unwrap();
            let bus = std::thread::spawn(move || a_bus(bus, &odd));
            let app = zbus::blocking::connection::Builder::async_io_unix_stream(ours)
                .build()
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            let mut heard = MessageIterator::from(&app);
            for _ in 0..2 {
                let said = app.call_method(None::<&str>, "/a", Some("a.b"), "Ask", &());
                let said = said.unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(said.body().deserialize::<&str>().unwrap(), ":1.7");
                if heard_of {
                    let odd = heard.next().unwrap().unwrap();
                    assert_eq!(odd.header().member().unwrap(), "Odd", "{what}");
                }
                let answer = heard.next().unwrap().unwrap();
                assert_eq!(answer.message_type(), message::Type::MethodReturn, "{what}");
            }
            drop((heard, app));
            // Ends as the app goes.
            assert!(bus.join().unwrap().is_err());
        }
    }
}
