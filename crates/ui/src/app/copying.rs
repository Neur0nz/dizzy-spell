//! Copying what is selected in the preview pane.
//!
//! The selection (`select`) says from where to where it goes in the text as it is shown. What is
//! copied is put together from the whole preview, of which the pane has made only what is in view;
//! of a text file from the file itself, as a long line is shown cut and its tabs as spaces, and of a
//! PDF from its pages, most of which the pane does not hold.

use crate::preview::Body;
use crate::select::Selected;
use crate::*;

/// The most bytes of text copied at once: other programs take their time over more.
const MOST: usize = 64 << 20;

impl App {
    pub(crate) fn copy_text(&mut self, selected: Selected) -> Task<Message> {
        // An open menu is for the entry, and so is Ctrl+C in it. While the pane still has the file
        // before, it is for the one selected since.
        let shown = self.shown.clone().filter(|_| self.menu.is_none());
        let Some(p) = shown.filter(|_| !self.pane_held()) else {
            return self.update(Message::Key(Press::CtrlC));
        };
        let rows = selected.from.row..=selected.to.row;
        let text = match &p.body {
            Body::Lines(_) | Body::Pages(_) => {
                let previews = self.previews.clone();
                let read = move || previews.copied(&p, selected, MOST);
                return Task::future(work::worker(read, copied));
            }
            Body::Doc(blocks) => {
                let block = |i: usize| blocks.get(i).map(|b| (i, 0, b.text()));
                let text = selected.of(rows.map_while(block));
                text.replace(preview::CELLS, "\t")
            }
            Body::Markdown(_) => selected.of(view::texts_in_markdown(&self.markdown, rows)),
            Body::Sheet(sheet) => {
                let cells = sheet.drawn.copied(&selected);
                return self.update(match cells.is_empty() {
                    true => Message::Key(Press::CtrlC),
                    false => Message::Acted(Acted::Copy("cells", cells)),
                });
            }
            _ => return self.same(),
        };
        self.update(copied(Ok(text)))
    }
}

fn copied(text: Result<String, &'static str>) -> Message {
    Message::Acted(match text {
        // The file got shorter meanwhile: nothing shows as selected.
        Ok(text) if text.is_empty() => return Message::Key(Press::CtrlC),
        Ok(text) => Acted::Copy("text", text),
        Err(why) => Acted::Flash(why.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::finding::tests::{choose, window};
    use crate::testing::run;
    use crate::view::testing::Live;
    use iced::keyboard::{self, key, Key, Modifiers};
    use iced::mouse::Interaction;

    const PROSE: &str = "# The plan\n\nSee [the site](https://example.com) and *more* words.\n\n\
        - one\n- two\n\n> said\n\n```\nlet a = 1;\nlet b = 2;\n```\n\n| a | b |\n|---|---|\n| c | d |\n\nThe end.\n";

    /// A window with these files, the first of them in the pane.
    fn live(files: &[(&str, &str)]) -> (Live, testkit::TempDir) {
        let files: Vec<_> = files.iter().map(|(n, s)| (*n, s.to_string())).collect();
        let (app, dir) = window(&files);
        let mut live = Live::new(app);
        live.settle();
        (live, dir)
    }

    /// Where a text that starts with `start` is in the window.
    fn place(live: &mut Live, start: &str) -> iced::Rectangle {
        let mut texts = live.texts();
        texts.extend(live.selectable());
        let mut found = texts.iter().filter(|(s, _)| s.starts_with(start));
        found
            .next_back()
            .unwrap_or_else(|| panic!("{start}: {texts:?}"))
            .1
    }

    /// Press, move and release from the start of one text to the end of another.
    fn drag(live: &mut Live, from: &str, to: &str) {
        let (from, to) = (place(live, from), place(live, to));
        live.press(from.x + 1.0, from.center_y());
        live.go(from.x + 9.0, from.center_y() + 9.0);
        live.go(to.x + to.width + 50.0, to.center_y());
        live.release();
        live.frame();
    }

    /// What Ctrl+C then puts on the clipboard, if it copies text.
    fn copied(live: &mut Live) -> Option<String> {
        let key = Key::Character("c".into());
        let sent = live.event(iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: key::Physical::Code(key::Code::KeyC),
            location: keyboard::Location::Standard,
            modifiers: Modifiers::CTRL,
            text: None,
            repeat: false,
        }));
        let copy = sent
            .into_iter()
            .find(|m| matches!(m, Message::CopyText(_)))?;
        written(&mut live.app, copy)
    }

    fn written(app: &mut App, message: Message) -> Option<String> {
        use iced::futures::StreamExt;
        use iced_winit::runtime::{task::into_stream, Action};
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build();
        let rt = rt.unwrap();
        let mut next = Some(message);
        while let Some(message) = next.take() {
            let mut actions = into_stream(app.update(message))?;
            while let Some(action) = rt.block_on(actions.next()) {
                match action {
                    Action::Clipboard(clipboard) => {
                        let iced_winit::runtime::clipboard::Action::Write { contents, .. } =
                            clipboard
                        else {
                            continue;
                        };
                        return Some(contents);
                    }
                    Action::Output(m) => {
                        next = Some(m);
                        break;
                    }
                    _ => {}
                }
            }
        }
        None
    }

    #[test]
    fn markdown_is_copied_from_one_paragraph_into_another() {
        let (mut live, _dir) = live(&[("a.md", PROSE)]);
        assert_eq!(copied(&mut live), None, "nothing is selected");
        drag(&mut live, "See", "one");
        let some = "See the site and more words.\none";
        assert_eq!(copied(&mut live).as_deref(), Some(some));
        assert_eq!(live.app.notice.as_deref(), Some("Copied the text"));
        // The code and the table too, and upwards.
        drag(&mut live, "The plan", "The end.");
        let all = "The plan\nSee the site and more words.\none\ntwo\nsaid\n\
            let a = 1;\nlet b = 2;\na\nb\nc\nd\nThe end.";
        assert_eq!(copied(&mut live).as_deref(), Some(all));
        let (end, top) = (place(&mut live, "The end."), place(&mut live, "two"));
        live.press(end.x + end.width + 9.0, end.center_y());
        live.go(top.x + 1.0, top.center_y());
        live.release();
        let up = &all[all.find("two").unwrap()..];
        assert_eq!(copied(&mut live).as_deref(), Some(up));
        // A press elsewhere ends it.
        live.press(300.0, 500.0);
        live.release();
        assert_eq!(copied(&mut live), None);
    }

    /// The box of a text file's lines, which are no texts of the window.
    fn lines(live: &mut Live) -> iced::Rectangle {
        let facts = place(live, "Size");
        let is = |live: &mut Live, x, y| live.shape(x, y) == Interaction::Text;
        let (x, y) = (facts.x + 60.0, facts.y + 80.0);
        let step = |live: &mut Live, dx: f32, dy: f32| {
            let mut n = 0.0;
            while is(live, x + dx * n, y + dy * n) {
                n += 1.0;
            }
            n
        };
        let (left, right) = (step(live, -1.0, 0.0), step(live, 1.0, 0.0));
        let (up, down) = (step(live, 0.0, -1.0), step(live, 0.0, 1.0));
        let at = iced::Point::new(x - left + 1.0, y - up + 1.0);
        iced::Rectangle::new(at, iced::Size::new(left + right, up + down))
    }

    #[test]
    fn a_double_click_takes_a_word_and_a_third_the_paragraph() {
        for name in ["a.md", "a.txt"] {
            let (mut live, _dir) = live(&[(name, "Some plain words.\n")]);
            let (x, y) = if name == "a.md" {
                let at = place(&mut live, "Some");
                (at.center_x(), at.center_y())
            } else {
                let at = lines(&mut live);
                (at.x + 80.0, at.y + 18.0)
            };
            let mut clicks = |n: usize| {
                for _ in 0..n {
                    live.press(x, y);
                    live.release();
                }
                copied(&mut live)
            };
            assert_eq!(clicks(1), None);
            assert_eq!(clicks(1).as_deref(), Some("plain"), "{name}");
            assert_eq!(clicks(1).as_deref(), Some("Some plain words."), "{name}");
        }
    }

    /// The button held past the pane's edge scrolls on, and what is copied goes from where it
    /// went down, long out of view and of what is held of the file, to there.
    #[test]
    fn a_text_file_is_selected_past_the_edge() {
        let text: String = (0..9_000).map(|i| format!("{i}\tline\n")).collect();
        let (mut live, _dir) = live(&[("a.txt", &text), ("b.txt", "other")]);
        let at = lines(&mut live);
        live.press(at.x + 1.0, at.y + 18.0);
        live.go(at.x + at.width / 2.0, at.y + at.height + 400.0);
        // The lines come as they are asked for.
        for _ in 0..12 {
            let sent = live.frames(60);
            let need = |m: &Message| matches!(m, Message::PreviewLines(..));
            if let Some(lines) = sent.into_iter().rev().find(need) {
                // What the window asked for itself nobody read.
                live.app.asking = None;
                let read = live.app.update(lines);
                run(&mut live.app, read);
            }
        }
        live.release();
        let copy = copied(&mut live).unwrap();
        let rows = copy.lines().count();
        assert!(text.starts_with(&copy), "{copy}");
        assert!((1_000..3_000).contains(&rows), "{rows}");
        // Shift takes it back up to a click.
        let shift = |m| iced::Event::Keyboard(keyboard::Event::ModifiersChanged(m));
        live.event(shift(Modifiers::SHIFT));
        live.press(at.x + at.width - 30.0, at.y + 18.0);
        live.release();
        live.event(shift(Modifiers::empty()));
        let less = copied(&mut live).unwrap();
        assert!(copy.starts_with(&less) && less.len() < copy.len());
        // Another file has nothing selected.
        choose(&mut live.app, 1);
        live.frame();
        assert_eq!(copied(&mut live), None);
    }

    #[test]
    fn a_long_document_is_selected_past_the_edge() {
        let text: String = (0..300).map(|i| format!("Paragraph {i}.\n\n")).collect();
        let (mut live, _dir) = live(&[("a.md", &text)]);
        let at = place(&mut live, "Paragraph 0.");
        live.press(at.x + 1.0, at.center_y());
        live.go(at.x + 300.0, live.app.height + 300.0);
        live.frames(60);
        live.release();
        let copy = copied(&mut live).unwrap();
        let rows = copy.lines().count();
        assert!(text.replace("\n\n", "\n").starts_with(&copy), "{copy}");
        assert!((40..200).contains(&rows), "{rows}");
    }

    #[test]
    fn a_link_in_text_that_can_be_selected_still_opens() {
        let (mut live, _dir) = live(&[("a.md", PROSE)]);
        let at = place(&mut live, "See");
        assert_eq!(live.shape(at.x + 5.0, at.center_y()), Interaction::Text);
        let site = at.x + 50.0;
        live.go(site, at.center_y());
        live.press(site, at.center_y());
        let sent = live.release();
        assert!(
            matches!(&sent[..], [Message::OpenLink(url)] if url.contains("example.com")),
            "{sent:?}"
        );
        assert_eq!(copied(&mut live), None);
    }

    /// Where nothing shows as selected, or the key is meant for the entry, it copies the path.
    #[test]
    fn ctrl_c_is_not_taken_where_it_is_for_the_file() {
        let (mut live, dir) = live(&[("a.txt", &"line\n".repeat(20)), ("b.txt", "other")]);
        let at = lines(&mut live);
        live.press(at.x + 1.0, at.y + 18.0 + 5.0 * crate::lines::line_h());
        live.go(at.x + at.width, at.y + 18.0 + 6.0 * crate::lines::line_h());
        live.release();
        assert_eq!(copied(&mut live).as_deref(), Some("line\nline"));
        let path = dir.join("a.txt").display().to_string();
        let _ = live.app.update(Message::RowMenu(0));
        assert!(live.app.menu.is_some());
        let from = Selected::default();
        let copy = written(&mut live.app, Message::CopyText(from));
        assert_eq!(copy.as_deref(), Some(path.as_str()));
        assert!(live.app.menu.is_none());
        // The file is shorter than what was selected of it by now.
        std::fs::write(dir.join("a.txt"), "line\n").unwrap();
        assert_eq!(copied(&mut live).as_deref(), Some(path.as_str()));
    }

    /// Read further, a list may become one row, and what was selected is in none.
    #[test]
    fn a_list_that_becomes_one_row_has_nothing_selected() {
        let text = |n: usize| "1. first\n".to_string() + &"1. some\n".repeat(n);
        let list = |n| iced::widget::markdown::parse(&text(n)).collect::<Vec<_>>();
        let (mut live, _dir) = live(&[("a.md", &text(90))]);
        drag(&mut live, "first", "first");
        assert!(copied(&mut live).is_some());
        live.app.markdown = list(95);
        assert!(copied(&mut live).is_some());
        // One further down leaves it.
        let after = text(90) + "\nwords\n\n" + &text(200);
        live.app.markdown = iced::widget::markdown::parse(&after).collect();
        assert!(copied(&mut live).is_some());
        live.app.markdown = list(200);
        assert_eq!(copied(&mut live), None);
    }

    #[test]
    fn the_cells_of_a_documents_table_are_copied_with_tabs() {
        use crate::preview::{Block, BlockKind, DocRun, Preview, CELLS};
        use crate::select::Pos;
        let (mut live, _dir) = live(&[("a.docx", "")]);
        let run = |text: String| DocRun {
            text,
            bold: false,
            italic: false,
            underline: false,
        };
        let row = |n: usize| Block {
            kind: BlockKind::TableRow,
            runs: vec![run(format!("a{n}")), run(format!("{CELLS}b{n}"))],
        };
        let ask = live.app.shown.as_ref().unwrap().ask.clone();
        let shown = Preview::of(ask, Body::Doc(vec![row(1), row(2)]));
        live.app.shown = Some(std::sync::Arc::new(shown));
        let pos = |row, at| Pos { row, nth: 0, at };
        let (from, to) = (pos(0, 1), pos(1, 99));
        let copy = Message::CopyText(Selected::new(from, to));
        assert_eq!(
            written(&mut live.app, copy).as_deref(),
            Some("1\tb1\na2\tb2")
        );
    }

    #[test]
    fn a_pdf_is_selected_from_page_to_page() {
        let (mut live, _dir) = live(&[("a.pdf", "")]);
        let page = live.selectable().swap_remove(0).1;
        // Where its one line starts.
        let line = page.y + page.height * 0.49;
        let (left, right) = (page.x + page.width * 0.11, page.x + page.width * 0.9);
        assert_eq!(live.shape(left + 10.0, line), Interaction::Text);
        assert_ne!(live.shape(left + 10.0, line + 60.0), Interaction::Text);
        live.press(left, line);
        live.release();
        assert_eq!(copied(&mut live), None);
        live.press(left, line);
        live.release();
        assert_eq!(copied(&mut live).as_deref(), Some("nothing"), "a word");
        live.press(left - 9.0, line);
        live.go(right, live.app.height + 100.0);
        live.frames(60);
        live.release();
        let copy = copied(&mut live).unwrap();
        assert!(copy.lines().count() > 1, "{copy}");
        assert!(copy.lines().all(|l| l == "nothing"), "{copy}");
    }

    #[test]
    fn a_block_of_cells_is_copied_with_tabs() {
        let csv = "name,sum\n\"a, b\",1\nc,2\nd,3\n";
        let (mut live, dir) = live(&[("a.csv", csv)]);
        let grid = live.selectable().swap_remove(0).1;
        let Body::Sheet(sheet) = &live.app.shown.as_ref().unwrap().body else {
            unreachable!()
        };
        let (xs, ys) = (sheet.drawn.xs.clone(), sheet.drawn.ys.clone());
        let cell = |row: usize, col: usize| {
            let corner = grid.position() + (iced::Vector::new(xs[col], ys[row]));
            let head = crate::sheetgrid::HEAD;
            (corner.x + head.width + 5.0, corner.y + head.height + 5.0)
        };
        let ((x, y), (to_x, to_y)) = (cell(2, 1), cell(1, 0));
        live.press(x, y);
        live.release();
        assert_eq!(
            copied(&mut live).as_deref(),
            Some("2"),
            "a click takes a cell"
        );
        live.press(x, y);
        live.go(to_x, to_y);
        live.release();
        assert_eq!(copied(&mut live).as_deref(), Some("a, b\t1\nc\t2"));
        assert_eq!(live.app.notice.as_deref(), Some("Copied the cells"));
        // An empty one leaves the key to the file, and the letters over the columns select none.
        let (x, y) = cell(8, 1);
        live.press(x, y);
        live.release();
        let path = dir.join("a.csv").display().to_string();
        assert_eq!(copied(&mut live), Some(path));
        live.press(x, grid.y + 5.0);
        live.release();
        assert_eq!(copied(&mut live), None);
    }

    /// Its first part is beside the letters over the columns, where a press selects nothing.
    #[test]
    fn the_scrollbar_of_a_sheet_leaves_what_is_selected() {
        let (mut live, _dir) = live(&[("a.csv", &"a,b\n".repeat(500))]);
        let grid = live.selectable().swap_remove(0).1;
        let head = crate::sheetgrid::HEAD;
        let kept = |live: &mut Live, x: f32| {
            live.press(grid.x + head.width + 5.0, grid.y + head.height + 5.0);
            live.release();
            live.press(x, grid.y + head.height / 2.0);
            live.release();
            copied(live).as_deref() == Some("a")
        };
        // The bar is somewhere at the window's right edge, and all the rest there selects nothing.
        let edge = live.app.width;
        let bar = (0..40).filter(|x| kept(&mut live, edge - *x as f32));
        assert!((4..20).contains(&bar.count()));
        assert!(!kept(&mut live, grid.x + 60.0));
    }

    /// What no file holds as text: the lines of one in hex, and those of a table that is none.
    #[test]
    fn lines_shown_otherwise_are_copied_as_shown() {
        let (mut live, _dir) = live(&[("a.bin", "\0\u{1}\0 hello, all of you\0")]);
        let at = lines(&mut live);
        live.press(at.x + 1.0, at.y + 18.0);
        live.go(at.x + at.width, at.y + 60.0);
        live.release();
        let copy = copied(&mut live).unwrap();
        let rows: Vec<&str> = copy.lines().collect();
        assert!(rows.len() == 2 && rows[1].starts_with("00000010"), "{copy}");
        assert!(rows[0].ends_with('|'), "{copy}");
    }
}
