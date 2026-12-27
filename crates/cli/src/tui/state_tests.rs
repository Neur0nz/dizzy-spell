use super::*;
use crate::tui::testing::{file, key, press};
use appcore::store::Saved;

fn app() -> App {
    let mut a = App::new("", Order::NEWEST, false);
    a.resize(80, 14);
    a.answers(Index::Ready("saved 14:32".into()), SystemTime::now());
    a
}

/// Answer what `a` asks with `n` files, as the program around it does.
fn answer(a: &mut App, n: usize) -> Do {
    let (search, window) = a.ask().expect("something to search for");
    rows(a, search.seq, window, n)
}

fn rows(a: &mut App, seq: u64, w: Window, n: usize) -> Do {
    let end = (w.from + w.rows).min(n);
    let items = (w.from..end).map(|i| file(&format!("/d/f{i}.txt")));
    a.found(seq, Found::Rows(w, items.collect()))
}

#[test]
fn enter_waits_for_the_answer_to_what_is_typed() {
    let mut a = app();
    assert_eq!(press(&mut a, "f"), Do::Nothing);
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Do::Nothing,
        "nothing is in yet"
    );
    assert_eq!(answer(&mut a, 3), Do::Act(Act::Open, "/d/f0.txt".into()));
    // The next letter makes the rows on the screen the last search's.
    press(&mut a, "f");
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Nothing);
    assert_eq!(
        key(&mut a, KeyCode::Esc),
        Do::Nothing,
        "Esc takes the Enter back"
    );
    assert_eq!(answer(&mut a, 3), Do::Nothing);
    assert_eq!(a.line.text, "ff");
}

#[test]
fn late_answers_are_dropped() {
    let mut a = app();
    press(&mut a, "a");
    let (old, window) = a.ask().unwrap();
    press(&mut a, "b");
    let (new, _) = a.ask().unwrap();
    rows(&mut a, old.seq, window, 5);
    assert!(a.busy() && a.items.is_empty());
    rows(&mut a, new.seq, window, 2);
    assert_eq!((a.busy(), a.reach()), (false, 2));
}

#[test]
fn rows_are_read_as_the_list_scrolls() {
    let mut a = app();
    press(&mut a, "f");
    answer(&mut a, 1000);
    assert_eq!(a.more(), None);
    let seq = a.seq;
    a.found(seq, Found::Count(Count::Exact(1000)));
    press_ctrl_end(&mut a);
    assert_eq!((a.selected, a.top), (999, 990));
    let w = a.more().expect("the end is not read yet");
    rows(&mut a, seq, w, 1000);
    assert!((a.top..1000).all(|i| a.row(i).is_some()));
    assert_eq!(a.more(), None);
    a.wheel(-3);
    assert_eq!((a.selected, a.top), (996, 987));
}

fn press_ctrl_end(a: &mut App) {
    a.press(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
}

#[test]
fn a_new_index_leaves_the_selection_where_it_is() {
    let mut a = app();
    press(&mut a, "f");
    answer(&mut a, 100);
    for _ in 0..15 {
        key(&mut a, KeyCode::Down);
    }
    a.answers(Index::Ready("saved 14:33".into()), SystemTime::now());
    // One file fewer before it.
    let (search, w) = a.ask().unwrap();
    let items = (w.from + 1..w.from + 1 + w.rows).map(|i| file(&format!("/d/f{i}.txt")));
    a.found(search.seq, Found::Rows(w, items.collect()));
    assert_eq!(a.selection().unwrap().name, "f15.txt");
    assert_eq!(a.selected, 14);
}

/// A list of 100 with `f15.txt` selected, and the search a new index asks for.
fn read_again() -> (App, Search, Window) {
    let mut a = app();
    press(&mut a, "f");
    answer(&mut a, 100);
    for _ in 0..15 {
        key(&mut a, KeyCode::Down);
    }
    a.answers(Index::Ready("saved 14:33".into()), SystemTime::now());
    let (search, w) = a.ask().unwrap();
    (a, search, w)
}

#[test]
fn moving_and_acting_go_on_while_a_new_index_answers() {
    let (mut a, search, w) = read_again();
    key(&mut a, KeyCode::Down);
    let open = Do::Act(Act::Open, "/d/f16.txt".into());
    assert_eq!(key(&mut a, KeyCode::Enter), open, "the row on the screen");
    assert_eq!(rows(&mut a, search.seq, w, 100), Do::Nothing);
    assert_eq!(a.selection().unwrap().name, "f16.txt");

    // Past the rows that were asked for: it stays there, and those are read next.
    let (mut a, search, w) = read_again();
    a.total = Some(100);
    press_ctrl_end(&mut a);
    rows(&mut a, search.seq, w, 100);
    assert_eq!(a.selected, 99);
    let w = a.more().expect("the end is not read yet");
    rows(&mut a, search.seq, w, 100);
    assert_eq!(a.selection().unwrap().name, "f99.txt");
}

#[test]
fn a_file_that_a_new_index_lacks_leaves_the_selection_near_it() {
    let (mut a, search, w) = read_again();
    let some = (w.from..w.from + w.rows).filter(|i| *i != 15);
    let items = some.map(|i| file(&format!("/d/f{i}.txt")));
    a.found(search.seq, Found::Rows(w, items.collect()));
    assert_eq!(a.selection().unwrap().name, "f16.txt");
    // Nearly all are gone.
    a.answers(Index::Ready("saved 14:34".into()), SystemTime::now());
    let (search, _) = a.ask().unwrap();
    let w = Window { from: 0, rows: 40 };
    rows(&mut a, search.seq, w, 3);
    assert_eq!(a.selection().unwrap().name, "f2.txt");
}

#[test]
fn a_waiting_enter_is_for_the_words_it_was_pressed_on() {
    let moves = |a: &mut App| a.wheel(1);
    let types = |a: &mut App| drop(press(a, "g"));
    let pastes = |a: &mut App| a.insert("g");
    let orders = |a: &mut App| {
        a.press(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT));
    };
    let all: [&dyn Fn(&mut App); 4] = [&moves, &types, &pastes, &orders];
    for (i, change) in all.into_iter().enumerate() {
        let mut a = app();
        press(&mut a, "f");
        key(&mut a, KeyCode::Enter);
        change(&mut a);
        assert_eq!(answer(&mut a, 3), Do::Nothing, "change {i}");
    }
}

#[test]
fn enter_right_after_a_wrong_query_is_put_right_waits() {
    let mut a = app();
    press(&mut a, "f");
    answer(&mut a, 3);
    press(&mut a, " dm:9x");
    a.ask();
    assert!(a.error.is_some());
    // The rows of the last search are no answer to this one.
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Nothing);
    key(&mut a, KeyCode::Backspace);
    key(&mut a, KeyCode::Backspace);
    press(&mut a, "today");
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Nothing);
    assert_eq!(answer(&mut a, 1), Do::Act(Act::Open, "/d/f0.txt".into()));
}

#[test]
fn nothing_is_awaited_while_no_index_answers() {
    let mut a = App::new("f", Order::NEWEST, false);
    assert!(a.ask().is_none() && !a.busy());
    a.answers(Index::Ready("saved 14:32".into()), SystemTime::now());
    assert!(a.ask().is_some() && a.busy());
}

#[test]
fn alt_keys_work_on_a_hebrew_keyboard_and_altgr_types() {
    let mut a = app();
    press(&mut a, "f");
    answer(&mut a, 1);
    let path = PathBuf::from("/d/f0.txt");
    // The keys of E, R and C.
    for (c, act) in [('ק', Act::Edit), ('ר', Act::Reveal), ('ב', Act::Copy)] {
        assert_eq!(alt(&mut a, c), Do::Act(act, path.clone()), "{c}");
    }
    let altgr = KeyModifiers::ALT | KeyModifiers::CONTROL;
    a.press(KeyEvent::new(KeyCode::Char('€'), altgr));
    assert_eq!(a.line.text, "f€");
}

#[test]
fn esc_clears_then_quits_and_the_picker_prints() {
    let mut a = app();
    a.picks = true;
    press(&mut a, "f");
    answer(&mut a, 1);
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Pick("/d/f0.txt".into()));
    assert_eq!(key(&mut a, KeyCode::Esc), Do::Nothing);
    assert!(a.home());
    assert_eq!(key(&mut a, KeyCode::Esc), Do::Quit);
}

#[test]
fn a_filter_being_typed_keeps_the_rows_and_a_wrong_one_says_so() {
    let mut a = app();
    press(&mut a, "f type:im");
    let (search, _) = a.ask().unwrap();
    assert_eq!(search.words, ["f"]);
    assert_eq!(search.query.file_type, None);
    a.write("f dm:9x".into());
    assert!(a.ask().is_none());
    assert!(a.error.as_deref().is_some_and(|e| e.starts_with("dm:9x")));
    a.write("content:x".into());
    assert!(a.ask().is_none());
    assert!(a.error.as_deref().is_some_and(|e| e.contains("window")));
    a.write("kill:x".into());
    assert!(a.ask().is_none());
    assert!(a.error.as_deref().is_some_and(|e| e.starts_with("kill:")));
}

#[test]
fn the_first_view_takes_a_saved_filter() {
    let mut a = app();
    a.suggested = vec![(file("/d/a.txt"), "Pinned here".into(), false)];
    a.first.suggested = vec![appcore::store::Opened {
        path: "/d/a.txt".into(),
        at: 0,
        is_dir: false,
        latest: false,
    }];
    a.first.saved = vec![Saved {
        name: "Big".into(),
        query: "size:>1gb".into(),
        folder: Some("/d".into()),
    }];
    assert_eq!(a.selection().unwrap().name, "a.txt");
    // The title, the suggestion, a gap, a title, the filter: a click on the last.
    a.click(LIST_TOP + 4);
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Nothing);
    assert_eq!(a.line.text, "size:>1gb");
    assert_eq!(a.ask().unwrap().0.query.scope, Some("/d".into()));
    // Backspace at the start takes the folder away.
    key(&mut a, KeyCode::Home);
    key(&mut a, KeyCode::Backspace);
    assert_eq!(a.line.scope, None);
}

#[test]
fn words_are_edited_as_in_a_shell() {
    let mut a = app();
    press(&mut a, "annual דוח 2025");
    ctrl(&mut a, 'w');
    assert_eq!(a.line.text, "annual דוח ");
    ctrl(&mut a, 'w');
    key(&mut a, KeyCode::Left);
    key(&mut a, KeyCode::Backspace);
    assert_eq!((a.line.text.as_str(), a.caret), ("annua ", 5));
    a.insert("l\nreport");
    assert_eq!(a.line.text, "annual report ");
    ctrl(&mut a, 'u');
    assert_eq!(a.line.text, " ");
}

#[test]
fn a_click_counts_the_second_line_of_the_selected_row() {
    let mut a = app();
    a.resize(48, 14);
    press(&mut a, "f");
    answer(&mut a, 50);
    a.click(LIST_TOP + 1);
    assert_eq!(a.selected, 0, "its own second line");
    a.click(LIST_TOP + 3);
    assert_eq!(a.selected, 2);
}

#[test]
fn what_the_history_keeps_is_the_words_then_the_filters() {
    let mut a = app();
    press(&mut a, "ext:pdf Report");
    assert_eq!(a.typed(), "report ext:pdf");
}

fn ctrl(a: &mut App, c: char) -> Do {
    a.press(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn alt(a: &mut App, c: char) -> Do {
    a.press(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

#[test]
fn the_actions_menu_is_about_the_row_it_was_opened_on() {
    let mut a = app();
    press(&mut a, "f");
    // It waits for the rows as Enter does.
    assert_eq!(ctrl(&mut a, 'k'), Do::Nothing);
    let path = PathBuf::from("/d/f0.txt");
    assert_eq!(answer(&mut a, 3), Do::History(path.clone()));
    // A new index has another file first.
    a.answers(Index::Ready("saved 14:33".into()), SystemTime::now());
    let (search, w) = a.ask().unwrap();
    a.found(search.seq, Found::Rows(w, vec![file("/d/new.txt")]));
    press(&mut a, "copy n");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Do::Act(Act::CopyName, path.clone())
    );
    assert!(a.menu.is_none());
    assert_eq!(a.line.text, "f", "the menu took what was typed");
    // The keys its lines name work in it, and its own closes it.
    ctrl(&mut a, 'k');
    assert_eq!(alt(&mut a, 'e'), Do::Act(Act::Edit, "/d/new.txt".into()));
    ctrl(&mut a, 'k');
    assert_eq!(ctrl(&mut a, 'k'), Do::Nothing);
    assert!(a.menu.is_none());
}

#[test]
fn what_went_to_the_trash_is_marked_until_the_index_is_read_again() {
    let mut a = App::new("f", Order::NEWEST, false);
    let at = |s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s);
    a.trashed("/d/a".into(), at(10));
    assert!(a.is_gone(Path::new("/d/a/f1.txt")) && !a.is_gone(Path::new("/d/ab")));
    // That one was read, or saved, while the file was still there.
    a.answers(Index::Ready("saved 14:32".into()), at(9));
    assert!(a.is_gone(Path::new("/d/a")));
    a.answers(Index::Ready("saved 14:33".into()), at(11));
    assert!(!a.is_gone(Path::new("/d/a")));
}

#[test]
fn alt_g_goes_to_the_folder_of_a_file_and_into_a_folder() {
    let mut a = App::new("f", Order::NEWEST, false);
    let into = |a: &mut App, path: &str, is_dir: bool| {
        let mut row = file(path).row;
        row.is_dir = is_dir;
        a.act_on(Act::Go, row)
    };
    assert_eq!(into(&mut a, "/d/f.txt", false), Do::Go("/d".into()));
    assert_eq!(into(&mut a, "/d/f", true), Do::Go("/d/f".into()));
    a.picks = true;
    assert_eq!(into(&mut a, "/d/f", true), Do::Nothing);
}

#[test]
fn the_trash_asks_and_enter_alone_keeps_the_file() {
    let mut a = app();
    press(&mut a, "f");
    answer(&mut a, 1);
    let ask = |a: &mut App| {
        ctrl(a, 'k');
        press(a, "move to");
        assert_eq!(key(a, KeyCode::Enter), Do::Nothing);
    };
    ask(&mut a);
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Nothing);
    assert!(a.menu.is_none());
    // So does Enter after anything typed.
    ask(&mut a);
    press(&mut a, "k ");
    a.insert("pasted");
    key(&mut a, KeyCode::Backspace);
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Nothing);
    assert!(a.menu.is_none());
    ask(&mut a);
    key(&mut a, KeyCode::Up);
    let path = PathBuf::from("/d/f0.txt");
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Act(Act::Trash, path));
}

#[test]
fn filters_and_orders_are_chosen_from_their_menus() {
    let mut a = app();
    press(&mut a, "f");
    ctrl(&mut a, 'f');
    // Type, then the choices of it; Esc goes back.
    key(&mut a, KeyCode::Enter);
    key(&mut a, KeyCode::Esc);
    assert!(a.menu.is_some());
    press(&mut a, ".pdf");
    key(&mut a, KeyCode::Enter);
    assert_eq!(a.line.text, "f ext:pdf");
    alt(&mut a, 'o');
    press(&mut a, "large");
    key(&mut a, KeyCode::Enter);
    assert_eq!(a.order, Order::LARGEST);
    // Nothing is like it: Enter does nothing, and the menu stays.
    alt(&mut a, 'o');
    press(&mut a, "zzz");
    assert_eq!(key(&mut a, KeyCode::Enter), Do::Nothing);
    assert!(a.menu.is_some());
}

#[test]
fn the_preview_follows_the_selection_and_drops_what_comes_late() {
    let mut a = app();
    a.resize(120, 14);
    press(&mut a, "f");
    answer(&mut a, 3);
    let (first, _) = a.ask_preview().expect("the first row");
    assert!(a.ask_preview().is_none());
    key(&mut a, KeyCode::Down);
    let (second, row) = a.ask_preview().unwrap();
    assert_eq!(row.name, "f1.txt");
    let says = |s: &str| Body::Says(s.into());
    a.previewed(first, says("late"));
    assert!(a.pane.as_ref().unwrap().body.is_none());
    assert!(a.awaits() && a.still_reading());
    a.previewed(second, says("it"));
    assert_eq!(a.pane.as_ref().unwrap().body, Some(says("it")));
    assert!(!a.awaits() && !a.still_reading());
    // After the editor it is read again; what was read shows meanwhile.
    a.edited();
    let (again, row) = a.ask_preview().expect("the same file");
    assert_eq!(row.name, "f1.txt");
    assert!(!a.still_reading() && a.ask_preview().is_none());
    assert_eq!(a.pane.as_ref().unwrap().body, Some(says("it")));
    a.previewed(again, says("new"));
    assert_eq!(a.pane.as_ref().unwrap().body, Some(says("new")));
    alt(&mut a, 'p');
    assert!(!a.previews() && a.ask_preview().is_none() && a.pane.is_none());
    a.resize(80, 14);
    alt(&mut a, 'p');
    assert!(a.notice.is_some(), "it says why there is none");
}

#[test]
fn the_preview_goes_when_nothing_is_found_and_not_before() {
    let mut a = app();
    a.resize(120, 14);
    press(&mut a, "f");
    answer(&mut a, 3);
    a.ask_preview();
    press(&mut a, "x");
    let (search, w) = a.ask().unwrap();
    assert!(a.ask_preview().is_none() && a.pane.is_some());
    rows(&mut a, search.seq, w, 0);
    assert!(a.ask_preview().is_none() && a.pane.is_none());
}

#[test]
fn a_bigger_terminal_keeps_the_end_of_the_preview_in_sight() {
    let mut a = app();
    a.resize(120, 14);
    press(&mut a, "f");
    answer(&mut a, 1);
    let (n, _) = a.ask_preview().unwrap();
    let lines = vec!["x".to_string(); 30];
    let numbered = false;
    a.previewed(n, Body::Lines { lines, numbered });
    a.scroll_preview(100);
    let top = |a: &App| a.pane.as_ref().unwrap().top;
    assert_eq!(top(&a), 23);
    a.resize(120, 24);
    assert_eq!(top(&a), 13);
    a.resize(120, 60);
    assert_eq!(top(&a), 0);
}

#[test]
fn the_menu_takes_what_the_history_holds_of_its_own_entry_alone() {
    let mut a = app();
    press(&mut a, "f");
    answer(&mut a, 1);
    ctrl(&mut a, 'k');
    let used = |path: &str| UsedItem {
        path: path.into(),
        uses: 1,
        last_used: None,
        short: 0.0,
        long: 0.0,
        home: true,
        lowered: false,
        pins: vec!["f".into()],
    };
    let has = |a: &App, name: &str| a.menu_lines().iter().any(|e| e.name == name);
    a.history_is(Path::new("/d/other"), Some(used("/d/other")));
    assert!(a.awaits() && has(&a, "Pin to the first view"));
    a.history_is(Path::new("/d/f0.txt"), Some(used("/d/f0.txt")));
    assert!(!a.awaits() && has(&a, "Unpin from the first view"));
    // The words lead results in the window alone.
    assert!(!a.menu_lines().iter().any(|e| e.name.contains('\u{201c}')));
}

#[test]
fn the_last_opened_have_a_title_of_their_own() {
    let mut a = app();
    let used = |p, latest| (file(p), String::new(), latest);
    a.suggest(vec![used("/d/a.txt", false), used("/d/b.txt", true)]);
    a.first.saved.clear();
    let titles = |a: &App| -> Vec<&str> {
        let title = |l| match l {
            HomeLine::Title(t) => Some(t),
            _ => None,
        };
        a.home_lines().into_iter().filter_map(title).collect()
    };
    assert_eq!(titles(&a), ["Suggested", "Recently opened"]);
    key(&mut a, KeyCode::Down);
    assert_eq!(a.selection().unwrap().name, "b.txt");
}

#[test]
fn a_shorter_first_view_keeps_a_line_marked() {
    let mut a = app();
    let two = ["/d/a.txt", "/d/b.txt"].map(|p| (file(p), String::new(), false));
    a.suggest(two.to_vec());
    key(&mut a, KeyCode::Down);
    assert_eq!(a.selection().unwrap().name, "b.txt");
    a.suggest(two[..1].to_vec());
    assert_eq!(
        (a.first.at, a.selection().unwrap().name.as_str()),
        (0, "a.txt")
    );
}
