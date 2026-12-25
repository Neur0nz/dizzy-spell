use super::view::{least, online, EDGE, SIDE, SIDE_FROM, SIZE_W};
use super::*;
use crate::testing::run;
use crate::view::testing::{placed, Live};
use crate::{ForShell, Kind, MenuKind};

/// The dark theme.
fn dark() -> Theming {
    Theming {
        dark: true,
        ..Theming::default()
    }
}

const FILES: &[(&str, usize)] = &[
    ("films/long.mkv", 40_000),
    ("films/short.mkv", 9_000),
    ("films/old/first.mp4", 20_000),
    ("code/main.rs", 700),
    ("code/target/main.o", 30_000),
    ("notes.txt", 5_000),
];

/// The window over a small indexed tree, with its first page.
struct Shown {
    dir: testkit::TempDir,
    app: App,
}

fn write(dir: &Path, files: &[(&str, usize)]) {
    for (path, size) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0; *size]).unwrap();
    }
}

fn shown() -> Shown {
    let dir = testkit::TempDir::new();
    write(&dir, FILES);
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_once();
    let (mut app, first) = App::space(
        engine,
        Theming::default(),
        Some(dir.to_path_buf()),
        String::new(),
    );
    run(&mut app, first);
    Shown { dir, app }
}

impl Shown {
    fn send(&mut self, m: Message) -> Vec<ForShell> {
        let task = self.app.update(m);
        run(&mut self.app, task)
    }

    fn say(&mut self, m: Msg) -> Vec<ForShell> {
        self.send(super::say(m))
    }

    fn press(&mut self, keys: &[Press]) {
        for &k in keys {
            self.send(Message::Key(k));
        }
    }

    /// The list scrolls to `y`.
    fn scroll(&mut self, y: f32) {
        if self.w().scrolled(y) {
            self.say(Msg::Scrolled);
        }
    }

    /// Type `query` in the search bar in place of what it holds.
    fn search(&mut self, query: &str) {
        self.app.line.filters.clear();
        self.send(Message::QueryChanged(query.into()));
    }

    fn w(&self) -> &Window {
        self.app.space.as_ref().unwrap()
    }

    fn page(&self) -> &Page {
        self.w().page.as_ref().unwrap()
    }

    fn names(&self) -> Vec<&str> {
        let p = self.page();
        let n = p.lines().len();
        (0..n).map(|i| p.entry(i).unwrap().name.as_str()).collect()
    }

    fn selected(&self) -> Option<&str> {
        self.w().selected_item().map(|i| i.name.as_str())
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.join(path)
    }

    fn menu(&self, name: &str) -> Option<Message> {
        let kinds = [MenuKind::Item, MenuKind::Actions].into_iter();
        let mut entries = kinds.flat_map(|k| self.app.menu_entries(k));
        Some(entries.find(|e| e.name == name)?.msg)
    }
}

/// The list stays scrolled where it was, and nothing is laid out anew, as a menu comes and
/// goes over the window.
#[test]
fn what_is_under_a_menu_keeps_its_state() {
    let mut s = shown();
    crate::view::testing::menus_keep_the_state(&mut s.app, "space");
}

/// A window this large, and a point in it over the list below the map.
const LARGE: Size = Size::new(1000.0, 1000.0);
const LISTED: (f32, f32) = (400.0, 850.0);

/// Turn the wheel by `y` over the list of `live`'s window and draw a frame: what that sent.
fn turn(live: &mut Live, y: f32) -> Vec<Message> {
    let delta = iced::mouse::ScrollDelta::Pixels { x: 0.0, y };
    let wheel = iced::mouse::Event::WheelScrolled { delta };
    let _ = live.go(LISTED.0, LISTED.1);
    let mut sent = live.event(iced::Event::Mouse(wheel));
    sent.extend(live.go(LISTED.0, LISTED.1));
    sent
}

/// The list goes under the wheel with no message, which would make every line of the window
/// anew, until lines come in view that are not read yet. One that came in view takes a press.
#[test]
fn the_list_scrolls_by_itself_as_far_as_it_is_read() {
    let dir = testkit::TempDir::new();
    let names: Vec<_> = (0..600).map(|i| format!("f{i:03}")).collect();
    let files: Vec<_> = names.iter().map(|n| (n.as_str(), 100)).collect();
    write(&dir, &files);
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_once();
    let (mut app, first) = App::space(
        engine,
        Theming::default(),
        Some(dir.to_path_buf()),
        String::new(),
    );
    run(&mut app, first);
    let resized = app.update(Message::Resized(LARGE));
    run(&mut app, resized);
    let mut live = Live::new(app);
    for _ in 0..3 {
        live.go(LISTED.0, LISTED.1);
    }
    let few = live.states().len();
    let sent = turn(&mut live, -400.0);
    assert!(sent.is_empty(), "{sent:?}");
    let rows = live.app.space.as_ref().unwrap().rows();
    assert!(rows.start > 9, "{rows:?}");
    live.press(LISTED.0, LISTED.1);
    live.release();
    let selected = live.app.space.as_ref().unwrap().selected();
    let line = selected.and_then(|s| s.line);
    assert!(line.is_some_and(|i| rows.contains(&i)), "{line:?}");
    // Past what was read.
    let sent = turn(&mut live, -1e6);
    let asks = |m: &Message| matches!(m, Message::Space(Msg::Scrolled));
    assert!(sent.iter().any(asks), "{sent:?}");
    // However far down, the window holds only the lines about the view.
    let now = live.states().len();
    assert!(now < 2 * few, "{now} after {few}");
}

/// What is set aside is unlimited, and its list makes only the lines in view.
#[test]
fn a_long_list_of_what_is_set_aside_is_made_only_where_it_shows() {
    use appcore::aside::{Held, Stamp};
    let mut s = shown();
    s.send(Message::Resized(LARGE));
    let stamp = Stamp {
        id: (0, 0),
        is_dir: false,
        link: false,
        size: 1,
        written: 0,
        names: 1,
        online: false,
    };
    let held = |i| Held {
        path: PathBuf::from(format!("/held/{i:05}")),
        bytes: 1,
        files: 1,
        beside: 0,
        online: 0,
        stamp,
    };
    let all: Vec<_> = (0..5_000).map(held).collect();
    s.say(Msg::Tray(tray::Msg::Held(all, None)));
    s.say(Msg::Tray(tray::Msg::Review(true)));
    let Shown { dir: _dir, app } = s;
    let mut live = Live::new(app);
    let sent = turn(&mut live, -60_000.0);
    assert!(sent.is_empty(), "{sent:?}");
    let states = live.states().len();
    assert!(states < 3_000, "{states}");
    // "Keep it", at the end of a line far down.
    let sent: Vec<_> = (600..760)
        .step_by(20)
        .flat_map(|x| {
            live.press(x as f32, LISTED.1);
            live.release()
        })
        .collect();
    let kept = sent.iter().find_map(|m| match m {
        Message::Space(Msg::Tray(tray::Msg::Drop(p))) => Some(p),
        _ => None,
    });
    let kept = kept.unwrap_or_else(|| panic!("{sent:?}"));
    assert!(kept.as_path() > Path::new("/held/01000"), "{kept:?}");
    let left = live.app.space.as_ref().unwrap().tray.holds(kept);
    assert_eq!(left, None);
}

/// What only a cloud service has is told apart in its line and beside the totals, and is set
/// aside with the size the disk gives it, so that nothing seems to have changed.
#[test]
fn what_is_online_only_is_said_so() {
    let dir = testkit::TempDir::new();
    write(&dir, FILES);
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_once();
    engine.pretend_online(&[&dir.join("films/long.mkv")]);
    let (mut app, first) = App::space(engine, Theming::default(), None, String::new());
    run(&mut app, first);
    let mut s = Shown { dir, app };
    let sizes = |s: &Shown| s.page().lines().iter().map(least).collect::<Vec<_>>();
    assert_eq!(s.names(), ["code", "films", "notes.txt"]);
    assert_eq!((s.page().bytes, s.page().online), (64_700, 40_000));
    assert!(online(s.app.tokens, s.page()).is_some());
    s.press(&[Press::Down, Press::Down, Press::Enter]);
    assert_eq!(s.names(), ["old", "short.mkv", "long.mkv"]);
    assert_eq!(sizes(&s)[2], "Online");
    s.say(Msg::Row(2));
    assert_eq!(s.selected(), Some("long.mkv"));
    assert_eq!(s.w().selected_item().unwrap().row.size, 40_000);
    s.say(Msg::Row(0));
    s.press(&[Press::Enter]);
    assert_eq!(s.names(), ["first.mp4"]);
    assert!(online(s.app.tokens, s.page()).is_none());
}

/// The window over `films` alone, `dir` being all of a drive.
fn on_a_drive() -> Shown {
    let dir = testkit::TempDir::new();
    write(&dir, FILES);
    let films = dir.join("films");
    over_a_drive(dir, films)
}

/// The window over `place`, `dir` being all of a drive.
fn over_a_drive(dir: testkit::TempDir, place: PathBuf) -> Shown {
    let engine = Engine::new(vec![place]);
    engine.index_once();
    let (mut app, first) = App::space(engine, Theming::default(), None, String::new());
    run(&mut app, first);
    let mut s = Shown { dir, app };
    let drive = engine::Drive::at(&s.dir).unwrap();
    let read = Arc::new((vec![drive], Some(Vec::new())));
    s.say(Msg::Drive(drive::Msg::Read(read)));
    s
}

#[test]
fn the_rest_of_a_drive_is_measured_when_asked_and_only_shown() {
    let mut s = on_a_drive();
    let name = |s: &Shown| format!("Measure the rest of {}", s.dir.display());
    let measure = s.menu(&name(&s)).unwrap();
    s.send(measure);
    // There, at the top of the drive, with what is small in one line.
    assert_eq!(s.w().ask.folder, *s.dir);
    assert_eq!(s.names(), ["films", "2 smaller files", "notes.txt"]);
    assert!(s.menu(&name(&s)).is_none());
    let again = format!("Measure {} again", s.dir.display());
    assert!(s.menu(&again).is_some());

    // The line of many is passed over, and a click on it selects nothing.
    s.press(&[Press::Down, Press::Down]);
    assert_eq!(s.selected(), Some("notes.txt"));
    s.press(&[Press::Up]);
    assert_eq!(s.selected(), Some("films"));
    s.press(&[Press::Esc]);
    s.say(Msg::Row(1));
    assert_eq!(s.selected(), None);
    // A search weighs the index alone.
    s.search("ext:o");
    assert_eq!(s.page().bytes, 0);
}

#[test]
fn the_top_bar_keeps_its_button_however_long_the_folder_is() {
    let long = "a folder with a name as long as the names of folders get to be at times";
    let mut s = shown();
    let deep = [s.at(long), s.at(&format!("{long}/{long}"))];
    let shallow = [format!("/{long}").into(), "/".into()];
    for folder in deep.into_iter().chain(shallow) {
        let named = folder.file_name().is_some();
        s.app.space.as_mut().unwrap().ask.folder = folder;
        for width in [560.0, 620.0, 700.0, 900.0, 1180.0] {
            s.app.width = width;
            let all = placed(&s.app, Size::new(width, 780.0));
            let end = all.iter().position(|(w, _)| w == "Open folder").unwrap();
            let (button, (words, name)) = (all[end].1, &all[end - 1]);
            assert!(button.width > 50.0, "{width}: {button:?}");
            assert!(name.x + name.width < button.x, "{width}: {name:?}");
            assert!(!named || name.width > 80.0, "{width}: {name:?}");
            // Cut with an ellipsis, not by the edge of its room.
            let wide = crate::view::sans_width(words, tk::sizes().body);
            assert!(wide <= name.width + 2.0, "{width}: {words} in {name:?}");
        }
    }
}

#[test]
fn what_can_go_is_listed_by_why_and_set_aside_together() {
    const MB: usize = 1 << 20;
    let dir = testkit::TempDir::new();
    write(
        &dir,
        &[
            ("a/Cargo.toml", 1),
            ("a/target/CACHEDIR.TAG", 1),
            ("a/target/x", 2 * MB),
            ("b/Cargo.toml", 1),
            ("b/target/CACHEDIR.TAG", 1),
            ("b/target/x", MB),
            ("crash.dmp", MB),
        ],
    );
    for name in ["one.iso", "two.iso"] {
        let f = std::fs::File::create(dir.join(name)).unwrap();
        f.set_len(101 * MB as u64).unwrap();
    }
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_once();
    let (mut app, first) = App::space(
        engine,
        Theming::default(),
        Some(dir.to_path_buf()),
        String::new(),
    );
    run(&mut app, first);
    let mut s = Shown { dir, app };
    // Not this computer's: the files are in its folder for temporary ones.
    s.say(Msg::Tray(tray::Msg::Places(tray::nothing_kept().into())));
    s.say(Msg::Tab(Tab::Tidy));
    assert_eq!(s.names(), ["Build output", "Crash dumps and logs"]);

    // However narrow the window, the button is there whole; the tabs stay where they are.
    for width in [480.0, 700.0, 900.0, 1180.0] {
        (s.app.width, s.app.height) = (width, 780.0);
        let tab_y = |s: &Shown| {
            let all = placed(&s.app, Size::new(width, 780.0));
            all.iter().find(|(w, _)| w == "Largest files").unwrap().1.y
        };
        let all = placed(&s.app, Size::new(width, 780.0));
        let side = if width >= SIDE_FROM { SIDE } else { 0.0 };
        let buttons = all.iter().filter(|(w, _)| w == "Set all aside");
        let right: Vec<f32> = buttons.map(|(_, at)| at.x + at.width).collect();
        assert_eq!(right.len(), 2);
        let sizes = all
            .iter()
            .filter(|(w, at)| w.ends_with("MB") && at.x > right[0]);
        assert!(sizes.count() >= 2, "{width}: sizes stand after the buttons");
        assert!(
            right.iter().all(|&x| x < width - side - EDGE - SIZE_W),
            "{width}"
        );
        let y = tab_y(&s);
        s.say(Msg::Tab(Tab::Contents));
        assert_eq!(tab_y(&s), y, "{width}");
        s.say(Msg::Tab(Tab::Tidy));
    }

    // Its lines open what they found, and are not selected themselves.
    s.say(Msg::Row(0));
    assert_eq!(s.selected(), None);
    s.press(&[Press::Right]);
    assert_eq!(
        s.names()[1..],
        ["target", "target", "Crash dumps and logs", "crash.dmp"]
    );
    s.press(&[Press::Down, Press::Down, Press::Down]);
    assert_eq!(s.selected(), Some("crash.dmp"));
    s.press(&[Press::Left]);
    assert_eq!(s.names().len(), 4);

    // Only what is as long is read, and one of each stays.
    let look = s.menu("Look for duplicate files").unwrap();
    s.send(look);
    s.say(Msg::Tidy(tidy::Msg::Show(Rule::Copies)));
    let names = s.names();
    assert_eq!(names[1], "Extra copies");
    let copy = names[2].to_string();
    let other = if copy == "one.iso" {
        "two.iso"
    } else {
        "one.iso"
    };
    let copy_of = |s: &Shown| s.page().copy_of(&s.at(&copy)).map(|c| c.other.clone());
    assert_eq!(copy_of(&s), Some(s.at(other)));

    let size = data::size(3 * MB as u64 + 2);
    let all = s
        .menu(&format!("Set aside: Build output ({size})"))
        .unwrap();
    s.send(all);
    for (path, held) in [("a/target", true), ("b/target", true), ("crash.dmp", false)] {
        assert_eq!(s.w().tray.holds(&s.at(path)).is_some(), held, "{path}");
    }
    // Where the other one is to go, the copy stays.
    s.say(Msg::Tidy(tidy::Msg::Show(Rule::Copies)));
    let line = |s: &Shown, n: &str| s.names().iter().position(|x| *x == n).unwrap();
    s.say(Msg::Tab(Tab::Contents));
    s.say(Msg::Row(line(&s, other)));
    s.press(&[Press::Delete]);
    assert!(s.w().tray.holds(&s.at(other)).is_some());
    s.say(Msg::Tidy(tidy::Msg::Aside(Rule::Copies)));
    assert!(s.w().tray.holds(&s.at(&copy)).is_none());
    // Nor does it go once one of them is not what was compared.
    s.say(Msg::Tray(tray::Msg::Clear));
    let f = std::fs::File::options()
        .write(true)
        .open(s.at(other))
        .unwrap();
    f.set_modified(std::time::UNIX_EPOCH).unwrap();
    s.say(Msg::Tidy(tidy::Msg::Aside(Rule::Copies)));
    assert!(s.w().tray.holds(&s.at(&copy)).is_none());
    assert!(s.app.notice.as_ref().unwrap().contains("changed since"));

    // With a search there is nothing to go by.
    s.say(Msg::Tab(Tab::Tidy));
    s.search("ext:iso");
    assert_eq!(s.page().rows(), 0);
    s.search("");
    assert_eq!(s.page().tidy().len(), 3);
    let _ = view(&s.app, s.w());
}

#[test]
fn what_was_measured_goes_once_the_index_takes_it_in() {
    let mut s = on_a_drive();
    let top = s.dir.to_path_buf();
    s.say(Msg::Drive(drive::Msg::Measure(top.clone())));
    let all = s.page().bytes;
    assert!(all > 69_000);
    let engine = Engine::new(vec![top.clone()]);
    engine.index_once();
    s.app.engine = engine;
    s.say(Msg::Due);
    assert_eq!(s.page().bytes, 104_700);
    assert_eq!(s.names(), ["films", "code", "notes.txt"]);
    // All of the drive is in the index: there is nothing to measure.
    assert!(s.w().offers_drive().is_none());
}

#[test]
fn what_was_measured_is_there_for_the_next_window() {
    let store = testkit::TempDir::new();
    let mut s = on_a_drive();
    let open = |s: &mut Shown| {
        let w = s.app.space.as_mut().unwrap();
        let read = w.drives.open(Some(store.to_path_buf()));
        run(&mut s.app, read);
        // It is none of the drives that are really there.
        let drive = engine::Drive::at(&s.dir).unwrap();
        s.say(Msg::Drive(drive::Msg::There(vec![drive])));
    };
    open(&mut s);
    s.say(Msg::Drive(drive::Msg::Measure(s.dir.to_path_buf())));
    let all = s.page().bytes;
    assert!(all > 69_000);
    let films = Some(s.at("films"));
    let (app, first) = App::space(
        s.app.engine.clone(),
        Theming::default(),
        films,
        String::new(),
    );
    s.app = app;
    run(&mut s.app, first);
    s.say(Msg::Up);
    assert_eq!(s.page().bytes, 69_000);
    open(&mut s);
    assert_eq!(s.page().bytes, all);
}

/// What the index skips, in `films` of `dir`.
const SKIPPED: &[(&str, usize)] = &[
    ("films/node_modules/lib/big.zip", 3 << 20),
    ("films/node_modules/a.js", 64 << 10),
    ("films/.git/x", 64 << 10),
];

/// The drives of the window are read anew, with `store` to keep what is measured in.
fn keep_in(s: &mut Shown, store: &Path) {
    let w = s.app.space.as_mut().unwrap();
    // It is none of the drives that are really there.
    drop(w.drives.open(Some(store.to_path_buf())));
    let drive = engine::Drive::at(&s.dir).unwrap();
    let kept = appcore::rest::read(store).ok();
    s.say(Msg::Drive(drive::Msg::Read(Arc::new((vec![drive], kept)))));
    s.say(Msg::Due);
}

#[test]
fn what_the_index_skips_is_measured_unasked() {
    let dir = testkit::TempDir::new();
    let store = testkit::TempDir::new();
    write(&dir, FILES);
    write(&dir, SKIPPED);
    let films = dir.join("films");
    let mut s = over_a_drive(dir, films);
    // With nowhere to keep it, it is not.
    assert_eq!(s.page().bytes, 69_000);
    keep_in(&mut s, &store);
    let skipped = (3 << 20) + (128 << 10);
    assert_eq!(s.page().bytes, 69_000 + skipped);
    // The window stays where it was, and what is outside is still to be asked for.
    assert_eq!(s.w().ask.folder, s.at("films"));
    assert_eq!(
        s.names(),
        [
            "node_modules",
            "1 file the index skips",
            "long.mkv",
            "old",
            "short.mkv"
        ]
    );
    let rest = format!("Measure the rest of {}", s.dir.display());
    assert!(s.menu(&rest).is_some());

    // It can be set aside, with all it holds.
    s.press(&[Press::Down]);
    assert_eq!(s.selected(), Some("node_modules"));
    s.press(&[Press::Delete]);
    assert_eq!(s.w().tray.holds(&s.at("films/node_modules")), Some(true));

    // Deleted, it goes from the window and from what is kept.
    s.say(Msg::Tray(tray::Msg::Go { for_good: true }));
    s.say(Msg::Tray(tray::Msg::Yes));
    assert!(!s.at("films/node_modules").exists());
    assert_eq!(s.names()[0], "1 file the index skips");
    let left = 64 << 10;
    assert_eq!(s.page().bytes, 69_000 + left);
    assert_eq!(appcore::rest::read(&store).unwrap()[0].sums().bytes, left);
    write(&s.dir, SKIPPED);

    // Another folder is indexed: all that was skipped is measured again.
    let engine = Engine::new(vec![s.at("films"), s.at("code")]);
    engine.index_once();
    s.app.engine = engine;
    s.say(Msg::Due);
    s.say(Msg::Go(s.dir.to_path_buf()));
    assert_eq!(s.page().bytes, 69_000 + 30_700 + skipped);

    // All of the drive takes its place, and stays when more is indexed.
    s.say(Msg::Drive(drive::Msg::Measure(s.dir.to_path_buf())));
    assert!(s.menu(&rest).is_none());
    let engine = Engine::new(vec![s.at("films")]);
    engine.index_once();
    s.app.engine = engine;
    s.say(Msg::Due);
    assert!(s.menu(&rest).is_none());
    assert!(s.page().bytes > 69_000 + 30_700 + skipped);
}

/// The saved measure of `store` is of two days ago, and the window starts from it.
fn two_days_later(s: &mut Shown, store: &Path) {
    let mut m = (*appcore::rest::read(store).unwrap()[0]).clone();
    m.at -= 2 * 24 * 60 * 60;
    appcore::rest::write(store, &[Arc::new(m)]).unwrap();
    s.app.space.as_mut().unwrap().drives = Drives::default();
    keep_in(s, store);
}

#[test]
fn what_was_measured_is_measured_again_a_day_later() {
    for (tag, place, outside) in [("whole", "", false), ("part", "films", true)] {
        let dir = testkit::TempDir::new();
        let store = testkit::TempDir::new();
        write(&dir, FILES);
        write(&dir, SKIPPED);
        let place = dir.join(place);
        let mut s = over_a_drive(dir, place);
        keep_in(&mut s, &store);
        s.say(Msg::Drive(drive::Msg::Measure(s.dir.to_path_buf())));
        assert_eq!(appcore::rest::read(&store).unwrap()[0].outside, outside);
        let was = s.page().bytes;
        write(&s.dir, &[("films/.git/y", 2 << 20)]);
        two_days_later(&mut s, &store);
        assert_eq!(appcore::rest::read(&store).unwrap()[0].outside, outside);
        assert_eq!(s.page().bytes, was + (2 << 20), "{tag}");

        // Moved to the bin, and brought back.
        let all = s.page().bytes;
        let git = s.at("films/.git");
        let w = s.app.space.as_mut().unwrap();
        let task = w.drives.gone(&[git]);
        run(&mut s.app, task);
        s.say(Msg::Due);
        assert_eq!(s.page().bytes, all - (2 << 20) - (64 << 10));
        s.say(Msg::Tray(tray::Msg::Back(None)));
        assert_eq!(s.page().bytes, all);
    }
}

/// Each is taken out off the window's thread. The one that comes while another is under way
/// starts from what that one made, and nothing shows what went meanwhile.
#[test]
fn two_deletes_at_once_both_count() {
    let dir = testkit::TempDir::new();
    let store = testkit::TempDir::new();
    write(&dir, FILES);
    write(&dir, SKIPPED);
    let films = dir.join("films");
    let mut s = over_a_drive(dir, films);
    keep_in(&mut s, &store);
    assert_eq!(s.page().bytes, 69_000 + (3 << 20) + (128 << 10));
    let gone = ["films/node_modules", "films/.git"].map(|p| s.at(p));
    let engine = s.app.engine.clone();
    let w = s.app.space.as_mut().unwrap();
    let first = w.drives.gone(&gone[..1]);
    let second = w.drives.gone(&gone[1..]);
    // Not a page of what was measured as if it were all there.
    let seq = w.seq;
    let _ = w.want(&engine, true);
    assert_eq!(w.seq, seq);
    run(&mut s.app, second);
    run(&mut s.app, first);
    assert_eq!(s.page().bytes, 69_000);
    assert_eq!(appcore::rest::read(&store).unwrap()[0].sums().bytes, 0);
}

/// A measure that ends after something it counted was deleted leaves that out.
#[test]
fn what_is_deleted_while_it_is_measured_is_not_in_the_measure() {
    let dir = testkit::TempDir::new();
    let store = testkit::TempDir::new();
    write(&dir, FILES);
    write(&dir, SKIPPED);
    let films = dir.join("films");
    let mut s = over_a_drive(dir, films);
    keep_in(&mut s, &store);
    let measured = s.w().drives.beside().measured[0].clone();
    let drive = engine::Drive::at(&s.dir).unwrap();
    let engine = s.app.engine.clone();
    let git = s.at("films/.git");
    let w = s.app.space.as_mut().unwrap();
    let measure = drive::Msg::Measure(s.dir.to_path_buf());
    drop(w.drives.update(measure, &engine, w.page.as_ref()));
    let gone = w.drives.gone(&[git]);
    run(&mut s.app, gone);
    let seq = s.w().drives.seq();
    s.say(Msg::Drive(drive::Msg::Measured(seq, Ok((measured, drive)))));
    assert_eq!(s.page().bytes, 69_000 + (3 << 20) + (64 << 10));
}

#[test]
fn what_was_measured_and_cannot_be_read_now_is_not_written_over() {
    let dir = testkit::TempDir::new();
    let store = testkit::TempDir::new();
    write(&dir, FILES);
    write(&dir, SKIPPED);
    let films = dir.join("films");
    let mut s = over_a_drive(dir, films);
    // There, and no file to read.
    std::fs::create_dir(store.join("measured")).unwrap();
    keep_in(&mut s, &store);
    s.say(Msg::Drive(drive::Msg::Measure(s.dir.to_path_buf())));
    assert!(s.page().bytes > 69_000);
    assert_eq!(s.app.notice, None);
    assert!(store.join("measured").is_dir());
}

#[test]
fn a_drive_with_nothing_indexed_is_measured_again_once_it_was() {
    let dir = testkit::TempDir::new();
    let away = testkit::TempDir::new();
    let store = testkit::TempDir::new();
    write(&dir, FILES);
    write(&away, &[("a", 10)]);
    let mut s = over_a_drive(dir, away.to_path_buf());
    keep_in(&mut s, &store);
    assert!(appcore::rest::read(&store).unwrap().is_empty());
    s.say(Msg::Drive(drive::Msg::Measure(s.dir.to_path_buf())));
    let at = |s: &Shown| s.w().drives.beside().measured[0].at;
    let first = at(&s);
    two_days_later(&mut s, &store);
    assert!(at(&s) >= first);
}

#[test]
fn a_measure_that_nobody_asked_for_says_nothing_when_it_fails() {
    let dir = testkit::TempDir::new();
    write(&dir, FILES);
    write(&dir, SKIPPED);
    let films = dir.join("films");
    let mut s = over_a_drive(dir, films);
    // No folder: nothing can be kept in it.
    let store = s.at("notes.txt");
    keep_in(&mut s, &store);
    assert!(s.page().bytes > 69_000);
    assert_eq!(s.app.notice, None);
}

#[test]
fn a_measure_that_was_stopped_shows_nothing() {
    let mut s = on_a_drive();
    let top = s.dir.to_path_buf();
    // Its end comes after the stop.
    let task = s
        .app
        .update(super::say(Msg::Drive(drive::Msg::Measure(top.clone()))));
    s.say(Msg::Drive(drive::Msg::Stop));
    run(&mut s.app, task);
    let name = format!("Measure the rest of {}", top.display());
    assert!(s.menu(&name).is_some());
    assert_eq!(s.page().bytes, 69_000);
}

#[test]
fn only_what_is_indexed_is_set_aside() {
    let mut s = on_a_drive();
    write(&s.dir, &[("big/one.zip", 3 << 20)]);
    s.say(Msg::Drive(drive::Msg::Measure(s.dir.to_path_buf())));
    assert_eq!(s.names(), ["big", "films", "2 smaller files", "notes.txt"]);
    s.press(&[Press::Up]);
    assert_eq!(s.selected(), Some("big"));
    assert!(s.menu("Set aside to delete").is_none());
    s.press(&[Press::Delete]);
    assert!(s.w().tray.holds(&s.at("big")).is_none());
    assert!(s.app.notice.as_ref().unwrap().contains("indexed folder"));
}

/// The window over `films`, chosen by a link to it from beside the drive, all of `dir`.
#[cfg(unix)]
fn on_a_drive_by_a_link() -> (testkit::TempDir, Shown) {
    let away = testkit::TempDir::new();
    let dir = testkit::TempDir::new();
    write(&dir, FILES);
    let way = away.join("way");
    std::os::unix::fs::symlink(dir.join("films"), &way).unwrap();
    (away, over_a_drive(dir, way))
}

#[cfg(unix)]
#[test]
fn what_is_in_a_place_chosen_by_a_link_is_set_aside() {
    let (_away, mut s) = on_a_drive_by_a_link();
    s.say(Msg::Go(s.at("films")));
    s.press(&[Press::Down]);
    assert_eq!(s.selected(), Some("long.mkv"));
    assert!(s.menu("Set aside to delete").is_some());
    s.press(&[Press::Delete]);
    assert_eq!(s.app.notice, None);
    assert_eq!(s.w().tray.holds(&s.at("films/long.mkv")), Some(true));
}

#[cfg(unix)]
#[test]
fn a_place_chosen_by_a_link_counts_once() {
    let (_away, mut s) = on_a_drive_by_a_link();
    write(&s.dir, &[("films/large.mkv", 3 << 20)]);
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    s.say(Msg::Drive(drive::Msg::Measure(s.dir.to_path_buf())));
    assert_eq!(s.w().ask.folder, *s.dir);
    assert_eq!(s.page().lines()[0].size, 69_000 + (3 << 20));
}

#[test]
fn a_measure_goes_with_its_drive() {
    let mut s = on_a_drive();
    let top = s.dir.to_path_buf();
    s.say(Msg::Drive(drive::Msg::Measure(top.clone())));
    let all = s.page().bytes;
    assert!(all > 69_000);
    let is = engine::Drive::at(&top).unwrap();
    let other = engine::Drive {
        id: is.id + 1,
        ..is.clone()
    };
    let again = format!("Measure {} again", top.display());
    for (there, bytes) in [
        (vec![], 69_000),
        (vec![is.clone()], all),
        (vec![other], 69_000),
        (vec![is], all),
    ] {
        let name = there.first().map(|_| match bytes == all {
            true => again.clone(),
            false => format!("Measure the rest of {}", top.display()),
        });
        s.say(Msg::Drive(drive::Msg::There(there)));
        assert_eq!(s.page().bytes, bytes);
        assert_eq!(s.w().offers_drive().map(|o| o.0), name);
    }
}

#[test]
fn how_far_a_measure_is_does_not_try_a_refused_search_again() {
    let mut s = on_a_drive();
    s.search("content:x");
    assert!(matches!(s.w().trouble, Some(No::Lens(_))));
    let task = s.app.update(super::say(Msg::Drive(drive::Msg::Measure(
        s.dir.to_path_buf(),
    ))));
    s.app.space.as_mut().unwrap().loading = None;
    let _ = s.app.update(super::say(Msg::Drive(drive::Msg::Tick(1))));
    assert!(s.w().loading.is_none());
    drop(task);
}

#[test]
fn the_arrows_walk_the_list_and_open_folders_in_place() {
    let mut s = shown();
    assert_eq!(s.names(), ["films", "code", "notes.txt"]);
    s.press(&[Press::Down]);
    assert_eq!(s.selected(), Some("films"));
    s.press(&[Press::Right]);
    assert_eq!(
        s.names(),
        ["films", "long.mkv", "old", "short.mkv", "code", "notes.txt"]
    );
    assert_eq!(s.selected(), Some("films"));
    s.press(&[Press::Right, Press::Down]);
    assert_eq!(s.selected(), Some("old"));
    // To the folder it lies in, which the next one closes.
    s.press(&[Press::Left]);
    assert_eq!(s.selected(), Some("films"));
    s.press(&[Press::Left]);
    assert_eq!(s.names(), ["films", "code", "notes.txt"]);
    s.press(&[Press::CtrlEnd]);
    assert_eq!(s.selected(), Some("notes.txt"));
    s.press(&[Press::Down, Press::Up]);
    assert_eq!(s.selected(), Some("code"));
    s.press(&[Press::Esc]);
    assert_eq!(s.selected(), None);
}

#[test]
fn enter_goes_into_a_folder_and_backspace_comes_back_to_it() {
    let mut s = shown();
    s.press(&[Press::Down, Press::Down, Press::Enter]);
    assert_eq!(s.w().ask.folder, s.at("code"));
    assert_eq!(s.names(), ["target", "main.rs"]);
    assert_eq!(s.page().bytes, 30_700);
    s.press(&[Press::Backspace]);
    assert_eq!(s.w().ask.folder, *s.dir);
    assert_eq!(s.selected(), Some("code"));
    // A second click on a line is Enter.
    s.say(Msg::Row(0));
    s.say(Msg::Row(0));
    assert_eq!(s.w().ask.folder, s.at("films"));
}

#[test]
fn typing_weighs_what_a_search_matches_and_escape_everything_again() {
    let mut s = shown();
    s.send(Message::TypeAhead("ext:mkv".into()));
    assert_eq!((s.page().bytes, s.page().files), (49_000, 2));
    assert_eq!(s.names(), ["films"]);
    // A search that cannot be weighed says so, over no page that is not its own.
    s.search("content:x");
    assert!(matches!(s.w().trouble, Some(No::Lens(_))));
    let said = crate::view::testing::texts(&s.app, SIZE).join("\n");
    assert!(
        said.contains("searching inside files is not available here"),
        "{said}"
    );
    let sized = format!("{}\nsearching", data::size(s.page().bytes));
    assert!(!said.contains(&sized), "{said}");
    s.press(&[Press::Esc]);
    assert!(s.w().trouble.is_none() && s.w().ask.lens.is_empty());
    assert_eq!(s.names(), ["films", "code", "notes.txt"]);
}

#[test]
fn tab_goes_through_the_lists_and_a_type_weighs_its_files() {
    let mut s = shown();
    s.press(&[Press::Tab]);
    assert_eq!(s.page().ask.tab, Tab::Largest);
    assert_eq!(s.names()[..2], ["long.mkv", "main.o"]);
    s.press(&[Press::Tab]);
    assert_eq!(s.page().ask.tab, Tab::Types);
    assert_eq!(s.page().types[0].ext, "mkv");
    s.press(&[Press::Tab, Press::ShiftTab]);
    assert_eq!(s.page().ask.tab, Tab::Types);
    s.say(Msg::Ext("mkv".into()));
    assert_eq!(s.page().ask.tab, Tab::Contents);
    assert_eq!(s.page().bytes, 49_000);
}

#[test]
fn a_click_on_a_box_selects_it_in_the_list_and_a_double_click_goes_in() {
    let mut s = shown();
    s.say(Msg::Map(Deed::Sized(appcore::treemap::Area {
        width: 400,
        height: 300,
        scale: 1.0,
    })));
    let tile = |s: &Shown, name: &str| {
        let p = s.page();
        let tiles = &p.picture.as_ref().unwrap().map.tiles;
        let named = |i: Entry| p.read(i).is_some_and(|e| e.name == name);
        tiles
            .iter()
            .position(|t| t.item.is_some_and(named))
            .unwrap() as u32
    };
    assert!(s.w().picture.is_some() && !s.w().names.is_empty());
    let first = tile(&s, "first.mp4");
    s.say(Msg::Map(Deed::Over(Some(first))));
    let over = s.w().over.as_ref().unwrap();
    assert_eq!(over.1.as_ref().unwrap().name, "first.mp4");
    s.say(Msg::Map(Deed::Click(first)));
    // The folders it lies in opened, down to it.
    assert_eq!(s.selected(), Some("first.mp4"));
    assert_eq!(
        s.names()[..5],
        ["films", "long.mkv", "old", "first.mp4", "short.mkv"]
    );
    assert_eq!(s.page().selected.as_ref().unwrap().line, Some(3));
    let object = tile(&s, "main.o");
    s.say(Msg::Map(Deed::RightClick(object)));
    assert_eq!(s.selected(), Some("main.o"));
    assert!(s.app.menu.is_some());
    // A file's box: into the folder it is in.
    s.app.menu = None;
    s.say(Msg::Map(Deed::DoubleClick(object)));
    assert_eq!(s.w().ask.folder, s.at("code/target"));
}

#[test]
fn a_change_on_the_disk_shows_and_what_went_is_let_go() {
    let mut s = shown();
    s.press(&[Press::CtrlEnd]);
    assert_eq!(s.selected(), Some("notes.txt"));
    std::fs::remove_file(s.at("notes.txt")).unwrap();
    write(&s.dir, &[("films/new.mkv", 7_000)]);
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    assert_eq!(s.names(), ["films", "code"]);
    assert_eq!(s.page().bytes, 106_700);
    assert_eq!(s.selected(), None);
    // The folder shown went too: the one above it.
    s.say(Msg::Go(s.at("code/target")));
    std::fs::remove_dir_all(s.at("code/target")).unwrap();
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    assert_eq!(s.w().ask.folder, s.at("code"));
    assert_eq!(s.names(), ["main.rs"]);
}

#[test]
fn a_page_for_a_folder_left_behind_is_not_shown() {
    let mut s = shown();
    let films = s.app.update(super::say(Msg::Go(s.at("films"))));
    let code = s.app.update(super::say(Msg::Go(s.at("code"))));
    run(&mut s.app, Task::batch([films, code]));
    assert_eq!(s.names(), ["target", "main.rs"]);
    assert!(s.w().loading.is_none() && s.w().newer.is_none());
}

/// The page asked for last, made here and now.
fn made_now(s: &Shown, took: Duration) -> Msg {
    let w = s.w();
    let (l, old) = (w.loading.as_ref().unwrap(), w.page.as_ref());
    let page = disk::load(
        &s.app.engine,
        w.drives.beside(),
        l.ask.clone(),
        old,
        false,
        &Stop::default(),
    );
    Msg::Made(w.seq, Box::new(page), took)
}

#[test]
fn a_change_whose_page_was_stopped_for_another_folder_still_shows() {
    let mut s = shown();
    write(&s.dir, &[("code/new.rs", 50_000)]);
    s.app.engine.index_once();
    let _ = s.app.update(Message::EngineChanged);
    assert!(s.w().due);
    let change = s.app.update(super::say(Msg::Due));
    let stop = s.w().loading.as_ref().unwrap().stop.clone();
    let go = s.app.update(super::say(Msg::Go(s.at("code"))));
    assert!(stop.stopped());
    run(&mut s.app, Task::batch([change, go]));
    assert_eq!(s.names(), ["new.rs", "target", "main.rs"]);
    assert!(!s.w().due && s.w().loading.is_none());
}

#[test]
fn a_change_while_a_page_is_made_waits_for_its_rest() {
    let mut s = shown();
    let _ = s.app.update(super::say(Msg::Go(s.at("code"))));
    let made = made_now(&s, Duration::from_secs(9));
    write(&s.dir, &[("code/new.rs", 50_000)]);
    s.app.engine.index_once();
    let _ = s.app.update(Message::EngineChanged);
    assert!(s.w().loading.is_some());
    // The folder asked for shows, and what changed a while later, not at once.
    let rest = s.app.update(super::say(made));
    assert_eq!(s.names(), ["target", "main.rs"]);
    assert!(s.w().loading.is_none() && s.w().due);
    run(&mut s.app, rest);
    assert_eq!(s.names(), ["new.rs", "target", "main.rs"]);
}

#[test]
fn a_folder_asked_for_does_not_wait_for_a_slow_change() {
    let mut s = shown();
    write(&s.dir, &[("code/new.rs", 50_000)]);
    s.app.engine.index_once();
    let _ = s.app.update(Message::EngineChanged);
    let _ = s.app.update(super::say(Msg::Due));
    let hour = Duration::from_secs(3600);
    // A page of an index that has changed again by the time it is there.
    let made = made_now(&s, hour);
    let _ = s.app.update(super::say(made));
    assert_eq!(s.w().looked.unwrap().1, hour);
    assert!(s.w().due && s.w().loading.is_none());
    let go = s.app.update(super::say(Msg::Go(s.at("code"))));
    assert!(s.w().loading.is_some());
    run(&mut s.app, go);
    assert_eq!(s.names(), ["target", "main.rs"]);
    // Nor does its page shorten the rest.
    assert_eq!(s.w().looked.unwrap().1, hour);
}

#[test]
fn an_index_done_while_a_page_was_tried_shows() {
    let dir = testkit::TempDir::new();
    write(&dir, FILES);
    let engine = Engine::new(vec![dir.to_path_buf()]);
    let (mut app, _) = App::space(
        engine.clone(),
        dark(),
        Some(dir.to_path_buf()),
        String::new(),
    );
    engine.index_once();
    let _ = app.update(Message::EngineChanged);
    assert!(app.space.as_ref().unwrap().loading.is_some());
    let no = Msg::Made(1, Box::new(Err(No::NoIndex)), Duration::ZERO);
    let next = app.update(super::say(no));
    run(&mut app, next);
    let w = app.space.as_ref().unwrap();
    assert_eq!(w.page.as_ref().map(|p| p.files), Some(6));
}

#[test]
fn a_search_that_cannot_be_weighed_is_tried_once_for_each_change() {
    let mut s = shown();
    s.search("content:x");
    s.app.engine.index_once();
    let seq = s.w().seq;
    assert_ne!(s.page().generation(), s.app.engine.generation());
    s.send(Message::EngineChanged);
    assert!(matches!(s.w().trouble, Some(No::Lens(_))));
    assert_eq!(s.w().seq, seq + 1);
    // Back to the search before: its page is older than that try.
    assert_ne!(s.page().generation(), s.app.engine.generation());
    s.press(&[Press::Esc]);
    assert_eq!(s.page().generation(), s.app.engine.generation());
}

#[test]
fn a_list_that_gets_shorter_shows_its_last_rows() {
    let mut s = shown();
    let many: Vec<String> = (0..90).map(|i| format!("many/{i:02}")).collect();
    let files: Vec<(&str, usize)> = many.iter().map(|p| (p.as_str(), 100)).collect();
    write(&s.dir, &files);
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    s.say(Msg::Go(s.at("many")));
    let row = tk::sizes().row;
    s.say(Msg::Height(Size::new(500.0, 5.0 * row)));
    s.scroll(85.0 * row);
    assert_eq!((s.page().rows(), s.w().rows()), (90, 85..90));
    // Some still do not fit.
    for p in &many[20..] {
        std::fs::remove_file(s.at(p)).unwrap();
    }
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    assert_eq!((s.page().rows(), s.w().rows()), (20, 15..20));
    assert_eq!(s.w().ask.rows, 15..20);
    assert!(s.page().entry(15).is_some());
    // The window made taller: the rows above come down.
    let taller = s
        .app
        .update(super::say(Msg::Height(Size::new(500.0, 8.0 * row))));
    // The list itself is scrolled as well.
    assert!(taller.units() > 0);
    run(&mut s.app, taller);
    assert_eq!((s.w().rows(), s.w().ask.rows.clone()), (12..20, 12..20));
    // All of them fit.
    for p in &many[3..20] {
        std::fs::remove_file(s.at(p)).unwrap();
    }
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    assert_eq!((s.page().rows(), s.w().scroll.get()), (3, 0.0));
    assert!(s.page().covers(&s.w().ask.rows));
}

#[test]
fn the_folder_above_one_that_went_shows_from_its_top() {
    let mut s = shown();
    let many: Vec<String> = (0..120).map(|i| format!("{i:03}")).collect();
    let deep: Vec<String> = many.iter().map(|n| format!("deep/{n}")).collect();
    let files: Vec<(&str, usize)> = many.iter().chain(&deep).map(|p| (&**p, 100)).collect();
    write(&s.dir, &files);
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    s.say(Msg::Go(s.at("deep")));
    let row = tk::sizes().row;
    s.say(Msg::Height(Size::new(500.0, 5.0 * row)));
    s.scroll(100.0 * row);
    assert_eq!(s.w().rows(), 100..105);
    std::fs::remove_dir_all(s.at("deep")).unwrap();
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    assert_eq!(s.w().ask.folder, *s.dir);
    assert!(s.page().rows() > 105);
    assert_eq!((s.w().scroll.get(), s.w().ask.rows.clone()), (0.0, 0..5));
    assert!(s.page().entry(0).is_some());
}

#[test]
fn a_click_read_after_the_double_click_went_in_opens_nothing() {
    let mut s = shown();
    s.say(Msg::Map(Deed::Sized(appcore::treemap::Area {
        width: 400,
        height: 300,
        scale: 1.0,
    })));
    let tiles = &s.page().picture.as_ref().unwrap().map.tiles;
    let films = tiles
        .iter()
        .position(|t| t.folder.is_some() && t.item.is_some());
    let films = films.unwrap() as u32;
    let click = s.app.update(super::say(Msg::Map(Deed::Click(films))));
    s.say(Msg::Go(s.at("films")));
    run(&mut s.app, click);
    assert_eq!(s.w().ask.folder, s.at("films"));
    assert!(s.w().ask.open.is_empty() && s.w().ask.selected.is_none());
}

#[test]
fn a_click_read_after_the_index_changed_selects_in_the_new_page() {
    let mut s = shown();
    s.say(Msg::Map(Deed::Sized(appcore::treemap::Area {
        width: 400,
        height: 300,
        scale: 1.0,
    })));
    let tiles = &s.page().picture.as_ref().unwrap().map.tiles;
    let notes = tiles.iter().position(|t| t.size == 5_000).unwrap() as u32;
    let click = s.app.update(super::say(Msg::Map(Deed::Click(notes))));
    let menu = s.app.update(super::say(Msg::Map(Deed::RightClick(notes))));
    write(&s.dir, &[("a/big.iso", 90_000), ("b/big.iso", 80_000)]);
    s.app.engine.index_once();
    s.send(Message::EngineChanged);
    assert_eq!(s.page().files, 8);
    run(&mut s.app, click);
    assert_eq!(s.selected(), Some("notes.txt"));
    let tile = s.page().selected.as_ref().unwrap().tile.unwrap();
    let map = &s.page().picture.as_ref().unwrap().map;
    assert_eq!(map.tiles[tile as usize].size, 5_000);
    // No menu, which would be of what was selected before.
    run(&mut s.app, menu);
    assert!(s.app.menu.is_none());
}

#[test]
fn the_picture_before_goes_once_its_own_time_is_up() {
    let mut s = shown();
    let before = Handle::from_rgba(1, 1, vec![0; 4]);
    s.app.space.as_mut().unwrap().before = Some((7, before));
    s.say(Msg::Settled(6));
    assert!(s.w().before.is_some());
    // While another page is made, too.
    let _ = s.app.update(super::say(Msg::Go(s.at("code"))));
    assert!(s.w().loading.is_some());
    let _ = s.app.update(super::say(Msg::Settled(7)));
    assert!(s.w().before.is_none());
}

#[test]
fn a_wide_window_reads_no_preview_and_still_changes_theme() {
    let mut s = shown();
    s.press(&[Press::CtrlEnd]);
    assert!(s.app.selected_item().is_some());
    s.send(Message::Resized(Size::new(1600.0, 900.0)));
    assert!(s.app.shown.is_none(), "no pane shows it");
    let theming = dark();
    let _ = s.app.paint(theming, false);
    assert_eq!(
        s.w().ask.colours,
        appcore::treemap::Look::of(&theming.tokens())
    );
}

#[test]
fn its_menu_has_what_works_here_and_leaves_searches_to_the_full_window() {
    let mut s = shown();
    assert!(s.menu("Go into folder").is_none());
    s.press(&[Press::Down]);
    assert!(s.menu("Go into folder").is_some());
    assert!(s.menu("Show disk space").is_none() && s.menu("Hide preview").is_none());
    assert!(s.menu("Pin to the first view").is_none());
    // What the shell does, chosen here, comes back out.
    let films = s.at("films");
    let search = s.menu("Search inside this folder").unwrap();
    assert!(matches!(
        &s.send(search)[..],
        [ForShell::InFull(m)] if matches!(&**m, Message::SearchIn(p) if *p == films)
    ));
    assert!(matches!(
        &s.send(Message::OpenSettings)[..],
        [ForShell::InFull(m)] if matches!(**m, Message::OpenSettings)
    ));
    s.press(&[Press::CtrlEnd]);
    assert!(s.menu("Go into folder").is_none() && s.menu("Open").is_some());
    // Closing it leaves the focus alone: the list has keys that the query field would take.
    s.send(Message::OpenMenu(MenuKind::Actions));
    assert!(s.app.menu.is_some());
    assert_eq!(s.app.update(Message::CloseMenu).units(), 0);
    assert!(s.app.menu.is_none());
}

#[test]
fn delete_sets_aside_and_takes_back_and_a_folder_takes_in_what_is_in_it() {
    let mut s = shown();
    let held = |s: &Shown, p: &str| s.w().tray.holds(&s.at(p));
    s.press(&[Press::Down, Press::Right, Press::Down]);
    assert_eq!(s.selected(), Some("long.mkv"));
    assert!(s.menu("Set aside to delete").is_some() && s.menu("Do not delete").is_none());
    s.press(&[Press::Delete]);
    assert_eq!(held(&s, "films/long.mkv"), Some(true));
    assert!(s.menu("Set aside to delete").is_none() && s.menu("Do not delete").is_some());
    // Its folder takes it in, and what is inside is not one of its own any more.
    s.press(&[Press::Up, Press::Delete]);
    assert_eq!(held(&s, "films"), Some(true));
    assert_eq!(held(&s, "films/long.mkv"), Some(false));
    s.press(&[Press::Down, Press::Delete]);
    assert_eq!(held(&s, "films"), Some(true));
    assert!(s.menu("Set aside to delete").is_none() && s.menu("Do not delete").is_none());
    s.press(&[Press::Up, Press::Delete]);
    assert_eq!(held(&s, "films"), None);
    assert_eq!(held(&s, "films/long.mkv"), None);
    assert!(s.at("films/long.mkv").exists());
}

#[test]
fn its_list_has_the_keys_while_it_shows() {
    let mut s = shown();
    s.press(&[
        Press::Down,
        Press::Down,
        Press::Delete,
        Press::Down,
        Press::Delete,
    ]);
    s.say(Msg::Tray(tray::Msg::Review(true)));
    assert!(s.w().tray.review && s.w().tray.has_enter());
    // Not into what is selected behind it.
    s.press(&[Press::Up, Press::Up, Press::Enter]);
    assert_eq!(s.w().ask.folder, *s.dir);
    assert_eq!(s.selected(), Some("notes.txt"));
    s.press(&[Press::Delete]);
    assert_eq!(s.w().tray.holds(&s.at("code")), None);
    assert_eq!(s.w().tray.holds(&s.at("notes.txt")), Some(true));
    // Empty, it goes.
    s.press(&[Press::Delete]);
    assert!(!s.w().tray.review);
}

#[test]
fn deleting_for_good_asks_first_and_only_a_yes_deletes() {
    let mut s = shown();
    s.press(&[Press::Down, Press::Down, Press::Delete]);
    s.say(Msg::Tray(tray::Msg::Review(true)));
    s.press(&[Press::ShiftDelete, Press::Enter]);
    assert!(s.at("code").exists());
    assert_eq!(s.w().tray.holds(&s.at("code")), Some(true));
    s.press(&[Press::ShiftDelete, Press::Tab, Press::Enter]);
    assert!(!s.at("code").exists() && s.at("films/long.mkv").exists());
    assert_eq!(s.w().tray.holds(&s.at("code")), None);
}

#[test]
#[cfg(target_os = "linux")]
fn one_press_moves_it_all_to_the_bin_and_restore_brings_it_back() {
    let mut s = shown();
    s.press(&[Press::Down, Press::Delete, Press::CtrlEnd, Press::Delete]);
    s.say(Msg::Tray(tray::Msg::Go { for_good: false }));
    assert!(!s.at("films").exists() && !s.at("notes.txt").exists());
    assert!(s.at("code/main.rs").exists());
    s.say(Msg::Tray(tray::Msg::Restore));
    assert_eq!(s.app.notice, None);
    assert_eq!(std::fs::read(s.at("films/long.mkv")).unwrap().len(), 40_000);
    assert!(s.at("notes.txt").exists());
}

#[test]
fn before_the_first_index_it_says_so_and_then_shows_it() {
    let dir = testkit::TempDir::new();
    write(&dir, FILES);
    let engine = Engine::new(vec![dir.to_path_buf()]);
    let (mut app, first) = App::space(
        engine.clone(),
        dark(),
        Some(dir.to_path_buf()),
        String::new(),
    );
    run(&mut app, first);
    let w = app.space.as_ref().unwrap();
    assert!(w.page.is_none() && w.trouble == Some(No::NoIndex));
    engine.index_once();
    let task = app.update(Message::EngineChanged);
    run(&mut app, task);
    let w = app.space.as_ref().unwrap();
    assert_eq!(w.page.as_ref().map(|p| p.files), Some(6));
    assert!(w.trouble.is_none());
}

/// The search bar is the main window's: what is typed there reads and is taken back the same.
#[test]
fn the_search_bar_has_filters_as_tokens_and_takes_them_back() {
    let mut s = shown();
    s.search("ext:mkv long");
    assert_eq!(crate::testing::words(&s.app), ["ext:mkv"]);
    assert_eq!(s.app.line.text, "long");
    assert_eq!((s.page().bytes, s.page().files), (40_000, 1));
    s.send(Message::RemoveFilter(Kind::Ext));
    assert_eq!(s.w().ask.lens, "long");
    s.send(Message::AddFilter(Filter::parse("ext:mp4").unwrap()));
    assert_eq!(s.page().bytes, 0);
    // Esc takes off the words, then the filters, then the selection.
    s.press(&[Press::Esc]);
    assert_eq!(
        (s.w().ask.lens.as_str(), s.page().bytes),
        ("ext:mp4", 20_000)
    );
    s.press(&[Press::Down, Press::Esc]);
    assert_eq!((s.w().ask.lens.as_str(), s.page().files), ("", 6));
    s.press(&[Press::Down, Press::Esc]);
    assert_eq!(s.selected(), None);
    // The cross.
    s.search("long");
    s.send(Message::ClearWords);
    assert_eq!(s.page().files, 6);
}

#[test]
fn a_filter_still_being_typed_leaves_the_page_and_a_wrong_one_is_refused() {
    let mut s = shown();
    s.search("long");
    for half in ["long type:im", "long :e", "long size:>1"] {
        let seq = s.w().seq;
        s.search(half);
        assert!(s.w().trouble.is_none(), "{half}");
        assert!(s.app.suggestions().is_some(), "{half}");
        if half != "long size:>1" {
            assert_eq!((s.w().seq, s.page().bytes), (seq, 40_000), "{half}");
        }
    }
    s.search("long dm:9x");
    assert!(matches!(s.w().trouble, Some(No::Lens(_))));
    // Taken back as far as it can be gone on with, it is no trouble any more.
    s.search("long dm:");
    assert!(s.w().trouble.is_none());
    assert_eq!(s.page().bytes, 40_000);
    // Nor is a name that Tab wrote in.
    s.search("long :ty");
    s.press(&[Press::Tab]);
    assert_eq!(s.app.line.text, "long type:");
    assert!(s.w().trouble.is_none());
    // A filter beside it counts meanwhile.
    s.send(Message::AddFilter(Filter::parse("ext:mp4").unwrap()));
    assert_eq!(
        (s.w().ask.lens.as_str(), s.page().bytes),
        ("ext:mp4 long", 0)
    );
}

/// Saved with the folder it is of, a search finds the same in the full window.
#[test]
fn a_search_saved_here_has_the_folder_shown() {
    let mut s = shown();
    s.app.store_dir = None;
    s.app.first.saved.clear();
    s.search("ext:mkv ");
    s.send(Message::SaveAs("All".into()));
    s.say(Msg::Go(s.at("films")));
    s.send(Message::SaveAs("Films".into()));
    let folders = |s: &Shown| -> Vec<_> {
        let saved = s.app.first.saved.iter();
        saved.map(|x| x.folder.clone()).collect()
    };
    assert_eq!(folders(&s), [None, Some(s.at("films"))]);
    s.say(Msg::Go(s.at("code")));
    s.search("");
    s.send(Message::ApplySaved(1));
    assert_eq!(s.w().ask.folder, s.at("films"));
    assert_eq!(s.page().bytes, 49_000);
    // One that names its folder keeps that alone.
    s.search("in:old first");
    assert_eq!(s.page().bytes, 20_000);
    s.send(Message::SaveAs("Old".into()));
    assert_eq!(folders(&s)[2], None);
}

#[test]
fn tab_writes_in_a_suggestion_while_typing_and_else_goes_to_the_next_list() {
    let mut s = shown();
    let past = ["long ext:mkv", "longer"].map(String::from);
    s.send(Message::Past(past.into()));
    s.search("lon");
    let said = crate::view::testing::texts(&s.app, SIZE);
    assert!(said.iter().any(|w| w == "Searched before"), "{said:?}");
    s.press(&[Press::Tab]);
    assert_eq!(s.w().ask.lens, "ext:mkv long");
    assert_eq!((s.page().files, s.w().ask.tab), (1, Tab::Contents));
    s.press(&[Press::Tab]);
    assert_eq!(s.w().ask.lens, "longer");
    s.press(&[Press::ShiftTab, Press::Esc]);
    assert_eq!((s.w().ask.lens.as_str(), s.page().files), ("lon", 1));
    // From the list, which has the keys once it is used.
    s.press(&[Press::Down]);
    assert_eq!(s.app.suggestions(), None);
    s.press(&[Press::Tab]);
    assert_eq!(
        (s.w().ask.lens.as_str(), s.w().ask.tab),
        ("lon", Tab::Largest)
    );
    s.press(&[Press::ShiftTab]);
    assert_eq!(s.w().ask.tab, Tab::Contents);
}

#[test]
fn a_type_is_weighed_beside_the_words_and_a_search_sent_here_is_in_the_bar() {
    let mut s = shown();
    s.search("main");
    s.say(Msg::Tab(Tab::Types));
    s.say(Msg::Ext("o".into()));
    assert_eq!(s.w().ask.tab, Tab::Contents);
    assert_eq!(
        (s.w().ask.lens.as_str(), s.page().bytes),
        ("ext:o main", 30_000)
    );
    // The folder of a search is the one shown, and no token.
    s.say(Msg::Show(s.at("films"), "ext:mkv short".into()));
    assert_eq!(s.w().ask.folder, s.at("films"));
    assert_eq!((s.app.line.text.trim(), s.page().bytes), ("short", 9_000));
    assert_eq!(crate::testing::words(&s.app), ["ext:mkv"]);
    assert_eq!(s.app.line.scope, None);
}

#[test]
fn its_filter_menu_has_what_can_be_weighed() {
    let mut s = shown();
    s.press(&[Press::CtrlF]);
    let menu = s.app.menu.as_ref().unwrap();
    assert_eq!(menu.kind, MenuKind::Filter);
    let entries = s.app.shown_entries();
    let has = |name: &str| entries.iter().any(|e| e.name == name);
    assert!(has(Kind::Ext.name()) && has(Kind::Size.name()));
    assert!(!has("In folder") && !has(Kind::Inside.name()));
    s.press(&[Press::CtrlF]);
    assert!(s.app.menu.is_none());
}
