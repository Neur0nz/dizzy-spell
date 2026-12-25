use super::*;
use crate::tui::look::Depth;
use crate::tui::menu::{Kind, Menu};
use crate::tui::state::{Found, Notice};
use crate::tui::testing::{file, press};
use appcore::search::Order;
use appcore::tokens::DARK;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use std::time::SystemTime;

fn app(w: u16, h: u16, text: &str, paths: &[&str]) -> App {
    let mut a = App::new("", Order::NEWEST, false);
    a.places = "Home".into();
    a.resize(w, h);
    a.answers(Index::Ready("saved 14:32".into()), SystemTime::now());
    press(&mut a, text);
    if let Some((search, window)) = a.ask() {
        let items: Vec<Item> = paths
            .iter()
            .map(|p| Item::new(file(p).row, &search.words))
            .collect();
        let n = items.len() as u64;
        a.found(search.seq, Found::Rows(window, items));
        a.found(search.seq, Found::Count(Count::Exact(n)));
    }
    a
}

/// The lines of the screen, and the terminal for a closer look.
fn drawn(a: &App) -> (Vec<String>, Terminal<TestBackend>) {
    let look = Look::new(&DARK, Depth::Full);
    let mut t = Terminal::new(TestBackend::new(a.size.0, a.size.1)).unwrap();
    t.draw(|f| draw(a, &look, f)).unwrap();
    let buf = t.backend().buffer();
    let line = |y| {
        let cells = (0..a.size.0).map(|x| buf[(x, y)].symbol());
        cells.collect::<String>().trim_end().to_string()
    };
    ((0..a.size.1).map(line).collect(), t)
}

const PATHS: [&str; 3] = [
    "/data/Reports/",
    "/data/Reports/report.pdf",
    "/data/my report.txt",
];

#[test]
fn a_wide_terminal_shows_every_column() {
    let mut a = app(112, 9, "report", &PATHS);
    a.preview = false;
    let (lines, t) = drawn(&a);
    let want = [
        " › report                                                                                             3 results",
        "",
        "   Name                                     Folder                                       Size       ↓ Modified",
        "▌  Reports/                                 /data                                                  14 Nov 2023",
        "   report.pdf                               /data/Reports                              180 KB      14 Nov 2023",
        "   my report.txt                            /data                                      180 KB      14 Nov 2023",
        "",
        "",
    ];
    assert_eq!(lines[..8], want);
    assert!(lines[8].starts_with(" ● Home, saved 14:32"), "{}", lines[8]);
    assert!(lines[8].ends_with("Esc clear"), "{}", lines[8]);
    let look = Look::new(&DARK, Depth::Full);
    let buf = t.backend().buffer();
    // "my report": the word is marked, the rest is not.
    assert_eq!(buf[(6, 5)].bg, look.hit.bg.unwrap());
    assert_ne!(buf[(4, 5)].bg, look.hit.bg.unwrap());
    // The selected row is filled to its end.
    assert_eq!(buf[(111, 3)].bg, look.selected.bg.unwrap());
}

#[test]
fn a_narrow_terminal_gives_the_selected_row_a_second_line() {
    let (lines, _) = drawn(&app(48, 9, "report", &PATHS));
    let want = [
        " › report                             3 results",
        "",
        "   Name  Newest                           Size",
        "▌  Reports/",
        "▌  /data                           14 Nov 2023",
        "   report.pdf                           180 KB",
        "   my report.txt                        180 KB",
        "",
        " ● saved 14:32       Enter open   Esc clear",
    ];
    assert_eq!(lines[..8], want[..8]);
    assert!(lines[8].contains("Enter open") && lines[8].ends_with("Esc clear"));
}

#[test]
fn hebrew_names_keep_the_columns_in_place() {
    let a = app(80, 9, "ד", &["/data/דוחות/דוח 2025.pdf", "/data/x.txt"]);
    let (lines, _) = drawn(&a);
    let want: String = ['2', '0', '2', '5', ' ', 'ח', 'ו', 'ד', '.', 'p', 'd', 'f']
        .iter()
        .collect();
    assert!(lines[3].starts_with(&format!("▌  {want}")), "{}", lines[3]);
    // The letters are single cells, so a column is as many characters in.
    let at = |l: &str| l.chars().position(|c| c == '/');
    assert_eq!(at(&lines[3]), at(&lines[4]));
}

#[test]
fn what_is_wrong_shows_where_it_can_be_read() {
    let (lines, _) = drawn(&app(80, 9, "x dm:9x", &[]));
    assert!(lines[1].starts_with("   dm:9x: "), "{}", lines[1]);
    let (lines, _) = drawn(&app(80, 9, "zzz", &[]));
    assert_eq!(lines[4], "   Nothing matches. Esc clears the words.");
    let mut a = app(80, 9, "x", &PATHS);
    a.notice = Some(Notice {
        text: "Could not open: no\x1b[31m program".into(),
        bad: true,
    });
    let (lines, _) = drawn(&a);
    assert!(lines[8].contains("Could not open: no"), "{}", lines[8]);
    assert!(!lines[8].contains('\x1b'));
}

#[test]
fn the_caret_stays_on_the_line_of_a_long_query() {
    let long = "a long query that goes on well past the end of its line";
    let mut a = app(40, 9, long, &[]);
    let (lines, mut t) = drawn(&a);
    assert!(lines[0].contains("its line"), "{}", lines[0]);
    assert!(t.get_cursor_position().unwrap().x < 40);
    a.caret = 0;
    let (lines, mut t) = drawn(&a);
    assert!(lines[0].starts_with(" › a long"), "{}", lines[0]);
    assert_eq!(t.get_cursor_position().unwrap().x, LEFT);
}

#[test]
fn any_size_draws() {
    let mut a = app(
        80,
        9,
        "report",
        &["/data/דוח/日本語の名前.txt", "/data/e\u{301}/"],
    );
    for (w, h) in [
        (1, 1),
        (8, 2),
        (8, 5),
        (9, 3),
        (20, 4),
        (63, 5),
        (64, 6),
        (65, 40),
        (300, 90),
    ] {
        a.resize(w, h);
        for scope in [None, Some("/data/a folder/of its own".into())] {
            a.line.scope = scope;
            let (_, mut t) = drawn(&a);
            assert!(t.get_cursor_position().unwrap().x < w);
        }
        a.ask_preview();
        for kind in [Kind::Order, Kind::Filter(None)] {
            a.menu = Some(Menu::new(kind));
            let (_, mut t) = drawn(&a);
            assert!(t.get_cursor_position().unwrap().x < w);
        }
        a.menu = None;
        let mut home = app(w, h, "", &[]);
        drawn(&home);
        home.first.saved = appcore::store::default_saved();
        drawn(&home);
    }
}

#[test]
fn a_roomy_terminal_shows_what_the_file_holds() {
    let mut a = app(112, 10, "report", &PATHS[1..]);
    a.ask_preview();
    let lines = ["fn a() {", "    report()", "}"].map(String::from);
    let numbered = true;
    a.previewed(
        1,
        Body::Lines {
            lines: lines.into(),
            numbered,
        },
    );
    let (lines, t) = drawn(&a);
    let beside = |y: usize| lines[y].chars().skip(62).collect::<String>();
    assert_eq!(beside(2), "│ report.pdf");
    assert_eq!(beside(3), "│ 180 KB  /data/Reports");
    assert_eq!(beside(6), "│ 2      report()");
    assert!(lines[3].starts_with("▌  report.pdf ") && lines[3].contains("180 KB      14 Nov 2023"));
    let look = Look::new(&DARK, Depth::Full);
    assert_eq!(t.backend().buffer()[(71, 6)].bg, look.hit.bg.unwrap());
}

#[test]
fn prose_goes_on_in_the_next_line_and_scrolls_by_what_shows() {
    let mut a = app(112, 10, "report", &PATHS[1..]);
    a.ask_preview();
    a.previewed(
        1,
        Body::Lines {
            lines: vec!["word ".repeat(60)],
            numbered: false,
        },
    );
    let beside = |a: &App, y: usize| drawn(a).0[y].chars().skip(64).collect::<String>();
    assert_eq!(beside(&a, 5), "word ".repeat(9).trim_end());
    assert_eq!(beside(&a, 6), beside(&a, 5));
    for _ in 0..50 {
        a.press(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Down,
            crossterm::event::KeyModifiers::ALT,
        ));
    }
    assert!(a.pane.as_ref().unwrap().top > 0);
    assert!(beside(&a, 5).starts_with("word"), "the end stays in sight");
}

/// The columns right of the list, where the preview is, with `lines` in it.
fn beside(a: &mut App, lines: &[&str], numbered: bool) -> Vec<String> {
    a.ask_preview();
    let lines = lines.iter().map(|l| l.to_string()).collect();
    a.previewed(1, Body::Lines { lines, numbered });
    let left = usize::from(a.list_width()) + 2;
    let text = |l: &String| l.chars().skip(left).collect::<String>();
    drawn(a).0[5..9].iter().map(text).collect()
}

#[test]
fn each_part_of_a_hebrew_line_runs_from_the_right() {
    let (a, b) = ('א', 'ב');
    let mut app = app(112, 10, "report", &PATHS[1..]);
    // The second part has Latin words alone, whose full stop goes to their left.
    let line = format!(
        "{} Word 2010.",
        [a, b, ' '].iter().collect::<String>().repeat(16)
    );
    let got = beside(&mut app, &[&line], false);
    assert!(got[0].ends_with(&String::from_iter([b, a])), "{got:?}");
    assert_eq!(got[1], format!("{:>47}", ".Word 2010"));
}

#[test]
fn a_hebrew_line_of_a_numbered_file_starts_at_the_right_and_leaves_the_numbers() {
    let (a, b, first) = ('א', 'ב', 'ג');
    let mut app = app(112, 10, "report", &PATHS[1..]);
    // As wide as the pane without its numbers: the end of the line is what does not show.
    let line = first.to_string() + &String::from_iter([a, b, ' ']).repeat(20);
    let got = beside(&mut app, &[line.trim(), &String::from_iter([a])], true);
    assert_eq!(got[0].chars().count(), 47);
    assert!(got[0].starts_with("1  "), "{got:?}");
    assert!(got[0].ends_with(first), "{got:?}");
    assert_eq!(got[1], format!("2{a:>46}"));
}

#[test]
fn what_went_to_the_trash_says_so_whatever_was_read_of_it() {
    let mut a = app(112, 10, "report", &PATHS[1..]);
    let (n, row) = a.ask_preview().unwrap();
    a.trashed(row.path, SystemTime::now());
    a.previewed(n, Body::Says("late".into()));
    assert!(drawn(&a).0[5].ends_with(&format!("│ In the {TRASH}")));
}

#[test]
fn a_saved_filter_keeps_its_name_beside_what_it_does() {
    let mut a = app(80, 24, "report", &PATHS);
    a.first.saved = appcore::store::default_saved();
    a.menu = Some(Menu::new(Kind::Filter(None)));
    let all = drawn(&a).0.join("\n");
    assert!(all.contains("@Recent code "), "{all}");
}

#[test]
fn a_menu_opens_over_the_list() {
    let mut a = app(80, 24, "report", &PATHS);
    a.press(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('k'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    let (lines, _) = drawn(&a);
    let all = lines.join("\n");
    for says in [
        "What to do with Reports",
        "Open ",
        "Alt+E │",
        "Pin to the first view",
    ] {
        assert!(all.contains(says), "{says} in\n{all}");
    }
    assert!(
        lines[3].starts_with("▌  Reports/"),
        "the list stays beside it"
    );
}
