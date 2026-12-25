use super::*;
use crate::testing::{app, messages, row};
use programs::{Id as Pid, Process};

fn process(pid: u32, parent: u32, name: &str, memory: u64) -> Process {
    Process {
        id: Pid {
            pid,
            started: u64::from(pid),
        },
        parent,
        name: name.into(),
        title: None,
        exe: Some(Path::new("/usr/bin").join(name).into()),
        command: None,
        memory: memory << 20,
        cpu: Some(5),
        own: true,
    }
}

/// Numbers that no process here has.
const FAR: u32 = 4_000_000_000;

fn running() -> Vec<Process> {
    vec![
        process(FAR, 1, "browser", 900),
        process(FAR + 1, FAR, "browser", 300),
        process(FAR + 2, 1, "editor", 500),
        process(FAR + 3, 1, "shell", 20),
        process(FAR + 4, 1, "shell", 10),
    ]
}

/// A reading of `processes` comes.
fn read(app: &mut App, processes: Vec<Process>) {
    read_held(app, processes, None);
}

/// The same, and those that have the file open that was asked about.
fn read_held(app: &mut App, processes: Vec<Process>, holders: Option<Vec<Pid>>) {
    let runs = Snapshot {
        processes,
        cpu: Some(120),
        memory: (8 << 30, 16 << 30),
    };
    let seq = app.procs.as_ref().unwrap().seq;
    let _ = app.update(say(Msg::Read(
        seq,
        Ok(super::Read {
            runs: Arc::new(runs),
            holders,
            took: Duration::ZERO,
        }),
    )));
}

/// A window whose line is `line`, over what `running` runs.
fn listing(line: &str) -> App {
    let mut app = app();
    let _ = app.update(Message::QueryChanged(line.into()));
    read(&mut app, running());
    app
}

fn press(app: &mut App, key: Press) -> Task<Message> {
    app.update(Message::Key(key))
}

fn names(app: &App) -> Vec<&str> {
    let list = &app.procs.as_ref().unwrap().list;
    list.lines().iter().map(|l| l.name.as_str()).collect()
}

fn selected(app: &App) -> Option<&str> {
    let list = &app.procs.as_ref().unwrap().list;
    list.selected().map(|(_, l)| l.name.as_str())
}

/// What opened has been there for long enough to be read.
fn seen(app: &mut App) {
    app.procs.as_mut().unwrap().opened = None;
}

fn entries(app: &App) -> Vec<String> {
    app.shown_entries().into_iter().map(|e| e.name).collect()
}

#[test]
fn a_line_that_begins_so_lists_programs_and_any_other_searches_files() {
    let mut app = listing("ps:");
    assert_eq!(names(&app), ["browser", "editor", "shell"]);
    let _ = app.update(Message::QueryChanged("ps:ed".into()));
    assert_eq!(names(&app), ["editor"]);
    let _ = app.update(Message::QueryChanged("ps".into()));
    assert!(app.procs.is_none());
    assert!(app.run.handle.is_some(), "files are searched again");
}

#[test]
fn programs_take_the_place_of_a_search_and_its_filters() {
    let mut app = app();
    let _ = app.update(Message::AddFilter(Filter::parse("type:doc").unwrap()));
    assert!(app.run.handle.is_some());
    let _ = app.update(Message::QueryChanged("ps:size:>1mb ".into()));
    assert!(app.run.handle.is_none() && app.line.filters.is_empty());
    assert_eq!(app.line.text, "ps:size:>1mb ");
    // A change to the index runs nothing meanwhile.
    let _ = app.update(Message::EngineChanged);
    assert!(app.run.handle.is_none());
}

#[test]
fn an_answer_to_a_sum_goes_and_comes_back() {
    let mut app = app();
    let _ = app.update(Message::QueryChanged("2+2".into()));
    let sum = app.answer().cloned();
    let _ = press(&mut app, Press::CtrlShiftP);
    read(&mut app, running());
    assert!(sum.is_some() && app.answer().is_none());
    let _ = press(&mut app, Press::Enter);
    assert_eq!(entries(&app)[0], "Close");
    let _ = press(&mut app, Press::Esc);
    let _ = press(&mut app, Press::Esc);
    assert_eq!(app.answer().cloned(), sum);
}

#[test]
fn esc_goes_back_to_the_search_they_were_shown_over() {
    let mut app = app();
    let _ = app.update(Message::QueryChanged("report type:doc ".into()));
    let before = (app.line.text.clone(), app.line.filters.clone());
    let _ = press(&mut app, Press::CtrlShiftP);
    assert_eq!(app.line.text, "ps:");
    let _ = app.update(Message::QueryChanged("ps:ed".into()));
    // First the words typed since.
    let _ = press(&mut app, Press::Esc);
    assert_eq!(app.line.text, "ps:");
    let _ = press(&mut app, Press::Esc);
    assert_eq!((app.line.text.clone(), app.line.filters.clone()), before);
    assert!(app.procs.is_none());
    // The key goes back too.
    let _ = press(&mut app, Press::CtrlShiftP);
    let _ = press(&mut app, Press::CtrlShiftP);
    assert_eq!((app.line.text.clone(), app.line.filters.clone()), before);
    // A line typed is only cleared.
    let mut app = listing("ps:ed");
    let _ = press(&mut app, Press::Esc);
    assert_eq!(app.line.text, "");
    assert!(app.procs.is_none());
}

#[test]
fn the_system_wide_shortcut_opens_the_summon_window_on_them_and_puts_it_away() {
    let mut app = app();
    app.summon = true;
    let _ = app.update(say(Msg::Summoned));
    assert_eq!(app.line.text, "ps:");
    let _ = press(&mut app, Press::Esc);
    assert!(app.dismiss);
    // Over a search in it, Esc brings that back.
    let mut app = crate::testing::app();
    app.summon = true;
    let _ = app.update(Message::QueryChanged("report".into()));
    let _ = app.update(say(Msg::Summoned));
    let _ = press(&mut app, Press::Esc);
    assert!(!app.dismiss);
    assert_eq!(app.line.text, "report");
    let _ = app.update(say(Msg::Summoned));
    let _ = app.update(say(Msg::Summoned));
    assert!(app.dismiss);
}

#[test]
fn enter_shows_what_can_be_done_and_never_ends_a_program() {
    let mut app = listing("ps:editor");
    let _ = press(&mut app, Press::Enter);
    let entries = entries(&app);
    let first = ["Close", "Force kill\u{2026}", "Show its file"];
    assert_eq!(entries[..3], first, "{entries:?}");
    assert!(entries.contains(&"Copy process ID".to_string()));
    for files in [
        "Filter\u{2026}",
        "Show preview",
        "Hide preview",
        "Processes",
    ] {
        assert!(!entries.contains(&files.to_string()), "{files}");
    }
    assert_eq!(app.menu_is_of().as_deref(), Some("editor"));
}

#[test]
fn enter_on_kill_asks_the_program_named_to_close() {
    let mut app = listing("kill:");
    // Nothing is named yet: Enter only shows what can be done.
    let _ = press(&mut app, Press::Enter);
    assert!(app.menu.is_some());
    let _ = press(&mut app, Press::Esc);

    let _ = app.update(Message::QueryChanged("kill:editor".into()));
    let mut task = press(&mut app, Press::Enter);
    if !programs::OFFERS_TO_SAVE {
        assert_eq!(entries(&app), ["Close editor", "Cancel"]);
        // Enter pressed twice is no yes.
        assert_eq!(press(&mut app, Press::Enter).units(), 0);
        seen(&mut app);
        task = press(&mut app, Press::Enter);
    }
    assert!(app.menu.is_none());
    let done = messages(task);
    let ended = done.iter().find_map(|m| match m {
        Message::Procs(Msg::Done(Deed::Close, name, _, targets)) => Some((&**name, targets.len())),
        _ => None,
    });
    assert_eq!(ended, Some(("editor", 1)), "{done:?}");
}

#[test]
fn enter_closes_no_program_that_was_not_named_nor_chosen() {
    // It went just before Enter: the next that matches is not taken for it.
    let mut app = listing("kill:e");
    assert_eq!(selected(&app), Some("editor"));
    let mut left = running();
    left.remove(2);
    read(&mut app, left);
    assert_eq!((names(&app)[0], selected(&app)), ("browser", None));
    assert_eq!(press(&mut app, Press::Enter).units(), 0);
    assert!(app.menu.is_none());

    // To have looked at the menu is no choice.
    let mut app = listing("kill:");
    for key in [Press::Enter, Press::Esc, Press::Enter] {
        let _ = press(&mut app, key);
    }
    assert_eq!(entries(&app)[0], "Close");

    // Only the way it was started mentions the word.
    let mut app = super::tests::app();
    let _ = app.update(Message::QueryChanged("kill:editor".into()));
    let mut shell = process(FAR, 1, "shell", 9);
    shell.command = Some("shell -c editor".into());
    read(&mut app, vec![shell]);
    let _ = press(&mut app, Press::Enter);
    assert_eq!(
        entries(&app)[0],
        "Close",
        "the menu, and nothing was asked to close"
    );
}

#[test]
fn a_program_asked_to_close_says_so_and_one_that_refused_why() {
    let mut app = listing("kill:editor");
    let w = app.procs.as_ref().unwrap();
    let targets = w.list.targets(&w.list.lines()[0].key);
    let done = |r| {
        say(Msg::Done(
            Deed::Close,
            "editor".into(),
            Arc::new(r),
            targets.clone(),
        ))
    };
    let seq = w.seq;
    let _ = app.update(done(Err(No::NotAllowed)));
    let said = app.notice.clone().unwrap();
    assert!(said.contains("administrator"), "{said}");
    assert_eq!(app.procs.as_ref().unwrap().list.lines()[0].asked, None);
    let _ = app.update(done(Ok(())));
    assert_eq!(app.notice.as_deref(), Some("Asked editor to close"));
    let w = app.procs.as_ref().unwrap();
    assert!(w.list.lines()[0].asked.is_some());
    // The readings of before are not waited for, and end.
    assert!(w.seq > seq);
    let late = app.update(say(Msg::Again(seq)));
    assert_eq!(late.units(), 0);
}

#[test]
fn several_that_run_on_their_own_are_closed_after_a_yes() {
    let mut app = listing("kill:shell");
    drop(press(&mut app, Press::Enter));
    assert_eq!(entries(&app), ["Close shell (2 processes)", "Cancel"]);
    let _ = press(&mut app, Press::Esc);
    assert!(app.menu.is_none());
    // The question is not there the next time the menu opens.
    let _ = press(&mut app, Press::Menu);
    assert_eq!(entries(&app)[0], "Close");
}

#[test]
fn a_force_kill_always_asks_first() {
    let mut app = listing("ps:browser");
    let _ = press(&mut app, Press::Enter);
    seen(&mut app);
    let _ = press(&mut app, Press::Down);
    let _ = press(&mut app, Press::Enter);
    let question = ["Force kill browser (2 processes)", "Cancel"];
    assert_eq!(entries(&app), question);
    // Typing does not find the yes.
    let _ = app.update(Message::MenuQuery("c".into()));
    assert_eq!(app.menu.as_ref().unwrap().at, 1, "on the no");
    // Nor does the second click of a double-click.
    assert_eq!(app.update(Message::MenuRun(0)).units(), 0);
    assert_eq!(entries(&app), question);
    // It is about what it asked of, and not about one that came since.
    let mut more = running();
    more.push(process(FAR + 5, 1, "browser", 1));
    read(&mut app, more);
    seen(&mut app);
    let done = messages(app.update(Message::MenuRun(0)));
    let ended = |m: &Message| match m {
        Message::Procs(Msg::Done(Deed::Kill, _, _, targets)) => Some(targets.len()),
        _ => None,
    };
    assert_eq!(done.iter().find_map(ended), Some(2), "{done:?}");
}

#[test]
fn a_program_that_is_closing_is_not_asked_again() {
    let mut app = listing("kill:editor");
    let w = app.procs.as_mut().unwrap();
    let targets = w.list.targets(&w.list.lines()[0].key);
    w.list.asked(&targets, Instant::now());
    let _ = press(&mut app, Press::Enter);
    assert_eq!(entries(&app)[0], "Close", "the menu");
}

#[test]
fn a_menu_opened_over_no_program_stays_about_none() {
    let mut app = app();
    let _ = app.update(Message::QueryChanged("ps:".into()));
    let _ = app.update(Message::OpenMenu(crate::MenuKind::Item));
    let before = entries(&app);
    read(&mut app, running());
    assert_eq!(entries(&app), before);
}

#[test]
fn a_minimized_window_reads_nothing() {
    let mut app = listing("ps:");
    let w = app.procs.as_ref().unwrap();
    let (seq, was) = (w.seq, w.list.shown());
    // Asked again later, and not read.
    let next = messages(app.update(say(Msg::Seen(seq, false))));
    let [Message::Procs(Msg::Again(s))] = next.as_slice() else {
        panic!("{next:?}");
    };
    assert_eq!(*s, seq);
    assert_eq!(app.procs.as_ref().unwrap().list.shown(), was);
    assert_eq!(app.update(say(Msg::Seen(seq - 1, true))).units(), 0);
}

#[test]
fn the_menu_stays_about_a_program_that_ended_meanwhile() {
    let mut app = listing("ps:");
    let _ = press(&mut app, Press::Down);
    let _ = press(&mut app, Press::Enter);
    let before = entries(&app);
    let mut left = running();
    left.remove(2);
    read(&mut app, left);
    assert_eq!(selected(&app), None);
    assert_eq!(entries(&app), before);
    assert_eq!(app.menu_is_of().as_deref(), Some("editor"));
}

#[test]
fn it_does_not_end_itself() {
    let mut app = app();
    let _ = app.update(Message::QueryChanged("kill:me".into()));
    read(&mut app, vec![process(std::process::id(), 1, "me", 1)]);
    let _ = press(&mut app, Press::Enter);
    assert_eq!(app.notice.as_deref(), Some("This is Dizzy Spell itself"));
}

#[test]
fn keys_move_through_the_list_and_open_a_program() {
    let mut app = listing("ps:");
    let _ = press(&mut app, Press::Down);
    assert_eq!(selected(&app), Some("editor"));
    let _ = press(&mut app, Press::CtrlHome);
    let _ = press(&mut app, Press::Tab);
    assert_eq!(
        names(&app),
        ["browser", "browser", "browser", "editor", "shell"]
    );
    let _ = press(&mut app, Press::CtrlEnd);
    assert_eq!(selected(&app), Some("shell"));
    let _ = press(&mut app, Press::PageUp);
    let _ = press(&mut app, Press::Tab);
    assert_eq!(names(&app).len(), 3);
    // What is for files does nothing.
    for key in [Press::CtrlF, Press::CtrlS, Press::CtrlI] {
        let _ = press(&mut app, key);
        assert!(app.menu.is_none() && app.procs.is_some(), "{key:?}");
    }
}

#[test]
fn tab_goes_on_through_the_names_it_offered() {
    let mut app = app();
    let _ = app.update(Message::QueryChanged(":".into()));
    let offered = app.suggestions().unwrap().0.choices;
    let n = offered.iter().position(|c| c.text == "ps:").unwrap();
    for _ in 0..=n {
        let _ = press(&mut app, Press::Tab);
    }
    assert_eq!(app.line.text, "ps:");
    assert!(app.procs.is_some());
    let _ = press(&mut app, Press::Tab);
    assert_eq!(app.line.text, "kill:");
    let _ = press(&mut app, Press::Esc);
    assert_eq!(app.line.text, ":");
    assert!(app.procs.is_none());
}

#[test]
fn the_disk_space_window_offers_no_programs() {
    let mut app = App::space(
        Engine::new(Vec::new()),
        appcore::themes::Theming::default(),
        None,
        String::new(),
    )
    .0;
    let _ = app.update(Message::QueryChanged(":".into()));
    let offered = app.suggestions().unwrap().0.choices;
    assert!(offered.iter().all(|c| c.text != "ps:"));
}

#[test]
fn a_file_s_menu_lists_what_has_it_open_and_esc_goes_back() {
    let mut app = app();
    let _ = app.update(Message::QueryChanged("report".into()));
    // The mark for text from right to left is part of the name, and not of a line.
    let path = PathBuf::from("/a/\u{200f}b.txt");
    let _ = app.update(say(Msg::Using(path.clone())));
    assert_eq!(app.line.text, "using:\"/a/b.txt\"");
    let using = |app: &App| app.procs.as_ref().unwrap().using.clone().map(|(_, p)| p);
    assert_eq!(using(&app).as_ref(), Some(&path));
    let editor = running()[2].id;
    read_held(&mut app, running(), Some(vec![editor]));
    assert_eq!(names(&app), ["editor"]);
    // Words after it search in those, and it stays the same file.
    let _ = app.update(Message::QueryChanged(format!("{} shell", app.line.text)));
    assert_eq!((using(&app), names(&app).len()), (Some(path), 0));
    let _ = press(&mut app, Press::Esc);
    assert_eq!(names(&app), ["editor"]);
    let _ = press(&mut app, Press::Esc);
    assert_eq!(app.line.text, "report");
    assert!(app.procs.is_none());
}

#[test]
fn only_a_file_can_be_asked_about() {
    let mut row = row("/a/b.txt");
    assert!(entry_using(&row).is_some());
    row.is_dir = true;
    assert!(entry_using(&row).is_none());
    // A folder, a path from nowhere, and what is not there.
    let reader = Mutex::default();
    let why = super::read(&reader, Some(&std::env::temp_dir())).unwrap_err();
    assert!(why.contains("folder"), "{why}");
    let why = super::read(&reader, Some(Path::new("b.txt"))).unwrap_err();
    assert!(why.contains("whole path"), "{why}");
    let why = super::read(&reader, Some(&std::env::temp_dir().join("no such file"))).unwrap_err();
    assert!(why.contains("not there"), "{why}");
}

#[test]
fn a_reading_that_hangs_holds_up_no_other() {
    let mut app = listing("using:\"/a\"");
    let hangs = app.procs.as_ref().unwrap().reader.clone();
    let _held = hangs.lock().unwrap();
    let seq = app.procs.as_ref().unwrap().seq;
    let _ = app.update(Message::QueryChanged("ps:".into()));
    let w = app.procs.as_ref().unwrap();
    assert!(w.reader.try_lock().is_ok() && w.seq > seq);
}

#[test]
fn a_path_being_typed_is_looked_up_once_it_rests() {
    let mut app = listing("ps:");
    let _ = app.update(say(Msg::Sort(By::Cpu)));
    let _ = app.update(Message::QueryChanged("using:\"/a".into()));
    let first = app.procs.as_ref().unwrap().seq;
    let _ = app.update(Message::QueryChanged("using:\"/ab".into()));
    assert_eq!(app.update(say(Msg::Again(first))).units(), 0);
    let w = app.procs.as_ref().unwrap();
    assert_eq!(w.list.order().by, By::Cpu, "the order stays");
    // It says what it waits for.
    let seq = w.seq;
    assert!(!w.slow);
    let _ = app.update(say(Msg::Slow(seq)));
    assert!(app.procs.as_ref().unwrap().slow);
}

#[test]
fn another_list_shows_nothing_of_the_one_before() {
    let mut app = listing("ps:");
    let _ = app.update(Message::QueryChanged("using:\"/a\"".into()));
    assert!(names(&app).is_empty());
    read_held(&mut app, running(), Some(Vec::new()));
    assert!(names(&app).is_empty());
    let _ = app.update(Message::QueryChanged("ps:".into()));
    read(&mut app, running());
    assert_eq!(names(&app).len(), 3);
}

#[test]
fn nothing_is_read_while_nobody_can_see_it() {
    let mut app = listing("ps:");
    let seq = app.procs.as_ref().unwrap().seq;
    let _ = app.update(Message::OpenSettings);
    assert_eq!(app.update(say(Msg::Again(seq))).units(), 0);
    assert!(app.procs.as_ref().unwrap().paused);
    let _ = app.catch_up();
    assert!(app.procs.as_ref().unwrap().paused);
    let _ = app.update(Message::CloseSettings);
    assert!(app.catch_up().units() > 0);
    assert!(!app.procs.as_ref().unwrap().paused);
}

#[test]
fn only_an_app_offers_to_show_its_processes() {
    let mut row = row("/a/notes.txt");
    assert!(entry_of(&row).is_none());
    let app = if cfg!(windows) { "exe" } else { "desktop" };
    row.path = PathBuf::from(format!("/a/notes.{app}"));
    row.ext = app.into();
    assert!(entry_of(&row).is_some());
}

#[test]
fn the_summon_window_is_as_high_as_the_programs() {
    let mut app = app();
    app.summon = true;
    app.width = 700.0;
    app.height = 300.0;
    let _ = app.update(Message::QueryChanged("ps:".into()));
    assert_eq!(app.summon_height(), 300.0, "until they are read");
    let many = |n| {
        (0..n)
            .map(|i| process(FAR + i, 1, &format!("p{i}"), 1))
            .collect()
    };
    read(&mut app, many(100));
    assert_eq!(app.summon_height(), crate::shell::SUMMON.height);
    read(&mut app, many(1));
    assert_eq!(app.summon_height(), SUMMON_MIN);
}

#[test]
fn readings_that_take_long_are_further_apart() {
    let ms = Duration::from_millis;
    assert_eq!(rest(true, ms(3)), SECOND);
    assert_eq!(rest(false, ms(3)), EVERY);
    assert_eq!(rest(false, ms(100)), ms(2000));
    assert_eq!(rest(true, ms(100)), SECOND);
    assert_eq!(rest(false, ms(60_000)), LONGEST_REST);
}

#[test]
fn a_server_that_is_away_takes_few_threads() {
    static UNDER_WAY: AtomicUsize = AtomicUsize::new(0);
    let waiting: Vec<Lookup> = std::iter::from_fn(|| Lookup::new(&UNDER_WAY)).collect();
    assert_eq!(waiting.len(), LOOKUPS);
    assert!(Lookup::new(&UNDER_WAY).is_none());
    // One that was refused holds no place, and one that ended gives its own back.
    drop(waiting);
    assert_eq!(UNDER_WAY.load(Ordering::Relaxed), 0);
    assert!(Lookup::new(&UNDER_WAY).is_some());
}
