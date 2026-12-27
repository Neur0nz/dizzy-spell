//! The preview pane's find line (`app::finding`): the words, how many matches there are, and the
//! buttons to the next one, the one before and out.

use super::*;
use crate::app::finding::{Finding, Msg};
use iced::widget::{stack, text_input};

/// What a screen reader and the empty field say.
const HINT: &str = "Find in this file";
/// The buttons after the field, as wide as the pane's hide button, and their marks.
const BUTTON: f32 = 28.0;
const MARK: f32 = 14.0;
const CROSS: f32 = 10.0;

/// The button that opens the line, `size` wide and high, its glass `mark`.
pub(crate) fn find_button<'a>(t: Tokens, size: f32, mark: f32) -> El<'a> {
    let glass = icons::glyph(Glyph::Search, t.ink_muted);
    let at = tooltip::Position::Bottom;
    let tips = "Find in this file  F3";
    tool(t, glass, [size, mark], Some(Msg::Open), HINT, tips, at)
}

pub(crate) fn find_line<'a>(app: &'a App, f: &'a Finding) -> El<'a> {
    let t = app.tokens;
    let s = tk::sizes();
    let touch = crate::system::touch();
    let count = count(app, f);
    let room = match count.is_empty() {
        true => tk::SPACE_SM,
        // As wide as it gets while the matches are gone through, so that the words stay cut
        // where they are.
        false => sans_width(&widest(f).unwrap_or(count.clone()), s.caption) + tk::SPACE_LG,
    };
    let (height, size) = match touch {
        true => (s.target, s.body),
        false => (BUTTON, s.caption),
    };
    let line = tk::line(size);
    let above = ((height - line) / 2.0).max(0.0);
    let field = text_input(HINT, &data::typed(&f.text))
        .id(app.find_id())
        .on_input(|words| Message::Find(Msg::Text(words)))
        .size(size)
        .line_height(iced::Pixels(line))
        .padding(Padding {
            top: above,
            bottom: above,
            left: tk::SPACE_SM,
            right: room,
        })
        .width(Length::Fill)
        .style(move |_, status| styles::field(t, status));
    let field = crate::a11y::named(field, Role::TextInput, HINT);
    let field = crate::touch::text_field(field);
    let field = crate::focus_told::focus_told(field, |on| Message::Find(Msg::Focus(on)));
    let count = container(label(count, s.caption, t.ink_muted))
        .width(Length::Fill)
        .height(height)
        .align_x(Alignment::End)
        .align_y(Alignment::Center)
        .padding([0.0, tk::SPACE_SM]);
    let some = f.count().is_some_and(|(n, _)| n > 0);
    let (button, mark, cross) = match touch {
        true => (s.target, s.icon, s.icon),
        false => (BUTTON, MARK, CROSS),
    };
    let ink = if some { t.ink_muted } else { t.ink_faint };
    let at = tooltip::Position::Bottom;
    let go = |picture, forward, name, tips| {
        let msg = some.then_some(Msg::Press(forward));
        tool(t, picture, [button, mark], msg, name, tips, at)
    };
    let (before, next) = ("Previous match", "Next match");
    let close = tool(
        t,
        icons::cross(t.ink_muted),
        [button, cross],
        Some(Msg::Close),
        "Close find",
        "Close  Esc",
        at,
    );
    row![
        stack![field, count].width(Length::Fill),
        go(icons::up(ink), false, before, "Previous match  Shift F3"),
        go(icons::down(ink), true, next, "Next match  F3"),
        close,
    ]
    .align_y(Alignment::Center)
    .into()
}

/// What stands at the field's end.
fn count(app: &App, f: &Finding) -> String {
    if f.text.trim().is_empty() {
        return String::new();
    }
    // Most files are looked through before the next frame, and a word for that short would only
    // flash.
    let long = app.shown.as_ref().is_some_and(|p| p.ask.heavy());
    match f.count() {
        _ if long && f.is_due() => "\u{2026}".into(),
        None => String::new(),
        Some((0, _)) => "No matches".into(),
        Some((n, more)) => of(f.number(), n, more),
    }
}

fn widest(f: &Finding) -> Option<String> {
    let (n, more) = f.count().filter(|(n, _)| *n > 0)?;
    Some(of(n, n, more))
}

fn of(at: usize, n: usize, more: bool) -> String {
    let more = if more { "+" } else { "" };
    format!("{} of {}{more}", group(at as u64), group(n as u64))
}

/// An icon button of the pane, `size` wide and high with its picture `mark`. Without a message
/// it does nothing now.
fn tool<'a>(
    t: Tokens,
    picture: svg::Handle,
    [size, mark]: [f32; 2],
    msg: Option<Msg>,
    name: &'static str,
    tips: &'static str,
    at: tooltip::Position,
) -> El<'a> {
    let b = button(mid(icon(picture, mark)))
        .width(size)
        .height(size)
        .padding([0.0, (size - mark) / 2.0])
        .on_press_maybe(msg.map(Message::Find))
        .flat_eased(t, tk::RADIUS_MD, false);
    tip(t, crate::a11y::named(b, Role::Button, name), tips, at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use crate::Press;
    use iced::{keyboard, Size};

    /// A window with a text file and a folder in its list, the file shown in the pane.
    fn window() -> Live {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        (app.width, app.height) = (1280.0, 800.0);
        app.first.saved.clear();
        app.line.text = "q".into();
        let mut folder = item("reports", "/home/ada", "");
        folder.row.is_dir = true;
        let file = item("notes.txt", "/home/ada", "");
        let ask = crate::preview::Ask::new(file.row.path.clone(), 1, 0, false);
        app.list.put(0, vec![file, folder], 2);
        let line = crate::textfile::plain_line;
        let body = Body::Lines(std::sync::Arc::new(crate::preview::Lines {
            total: 2,
            start: 0,
            lines: vec![line("a budget"), line("the budget")],
            widest: 10,
            capped: false,
            grey: false,
            hex: false,
        }));
        app.shown = Some(std::sync::Arc::new(Preview::of(ask, body)));
        Live::new(app)
    }

    fn typed(live: &mut Live, key: keyboard::Key, text: Option<&str>) -> Vec<Message> {
        live.event(iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: text.map(Into::into),
            repeat: false,
        }))
    }

    fn at(live: &Live, name: &str) -> iced::Rectangle {
        let size = Size::new(live.app.width, live.app.height);
        let heard = heard(&live.app, size);
        let node = heard.nodes.iter().find(|(_, n)| n.label() == Some(name));
        let b = node.unwrap_or_else(|| panic!("no {name}")).1.bounds();
        let b = b.expect("a place");
        let (x, y) = (b.x0 as f32, b.y0 as f32);
        iced::Rectangle::new(
            iced::Point::new(x, y),
            Size::new(b.x1 as f32 - x, b.y1 as f32 - y),
        )
    }

    fn click(live: &mut Live, name: &str) -> Vec<Message> {
        let at = at(live, name).center();
        live.press(at.x, at.y);
        live.release()
    }

    /// The line says when what is typed goes to it, but for the Esc that ends it: that is still
    /// the line's when it reaches the window.
    #[test]
    fn the_field_tells_of_its_focus() {
        let mut live = window();
        click(&mut live, HINT);
        let finding = |live: &Live| live.app.finding.as_ref().map(|f| f.focused);
        assert_eq!(finding(&live), Some(true));
        // The line's own field has the button's name.
        let field = at(&live, "Previous match");
        let x = field.x - 60.0;
        let sent = live.press(x, field.center_y());
        live.release();
        let told = |sent: &[Message], on: bool| {
            sent.iter()
                .any(|m| matches!(m, Message::Find(Msg::Focus(o)) if *o == on))
        };
        assert!(told(&sent, true), "{sent:?}");
        let sent = typed(&mut live, keyboard::Key::Character("b".into()), Some("b"));
        assert!(
            sent.iter()
                .any(|m| matches!(m, Message::Find(Msg::Text(s)) if s == "b")),
            "{sent:?}"
        );
        let esc = keyboard::Key::Named(keyboard::key::Named::Escape);
        assert!(typed(&mut live, esc, None).is_empty());
        assert!(!told(&live.frame(), false), "nor later");
        assert_eq!(finding(&live), Some(true));
        let _ = live.app.update(Message::Key(Press::Esc));
        assert_eq!(finding(&live), None);
        // A click elsewhere takes the focus.
        click(&mut live, HINT);
        live.press(x, field.center_y());
        live.release();
        let sent = live.press(20.0, 700.0);
        assert!(told(&sent, false), "{sent:?}");
    }

    /// The line keeps its place in the tree, and so its focus, as the entry changes and while the
    /// next one is read.
    #[test]
    fn the_preview_keeps_its_place_under_the_line() {
        let mut live = window();
        let before = live.states();
        click(&mut live, HINT);
        assert_eq!(live.lost(&before), 0, "opening it");
        let open = live.states();
        live.app.shown = None;
        assert!(live.app.pane_waits() && live.app.find_line().is_some());
        let gone = live.lost(&open);
        live.app.finding = None;
        assert!(
            gone < live.lost(&open),
            "only the preview's own went before"
        );
    }

    #[test]
    fn the_current_match_has_a_ring() {
        let mut live = window();
        click(&mut live, HINT);
        let ring = live.app.tokens.spell.into_rgba8();
        let near = |rgba: &[u8]| {
            let is = |p: &[u8; 4]| p[..3].iter().zip(ring).all(|(a, b)| a.abs_diff(b) < 30);
            let rows = rgba.as_chunks::<{ 1280 * 4 }>().0.iter().enumerate();
            // In the pane's box, under the line.
            let rows = rows.filter(|(y, _)| *y > 265);
            let hit = |row: &[u8]| row[880 * 4..].as_chunks::<4>().0.iter().any(is);
            rows.filter(|(_, r)| hit(*r)).map(|(y, _)| y).min()
        };
        let task = live.app.update(Message::Find(Msg::Text("budget".into())));
        assert_eq!(near(&painted_now(&live.app, 1280.0, 800.0)), None);
        drop(task);
        let look = live.app.finding.as_ref().unwrap().look();
        let at = |row| crate::found::At {
            row,
            part: 0.0,
            nth: 0,
        };
        let found = crate::preview::Found {
            places: crate::preview::Places::of(vec![at(0), at(1)]),
            deeper: None,
        };
        let _ = live
            .app
            .update(Message::Find(Msg::Found(look, Some(Box::new(found)))));
        let first = near(&painted_now(&live.app, 1280.0, 800.0)).expect("a ring");
        let _ = live.app.update(Message::Find(Msg::Next(true)));
        let second = near(&painted_now(&live.app, 1280.0, 800.0)).expect("a ring");
        assert!(second > first + 10, "{first} and {second}");
        assert!(live.texts().iter().any(|(s, _)| s == "2 of 2"));
    }

    /// The settings stand where the whole window did, and the field comes back without the focus.
    #[test]
    fn a_field_that_was_away_has_no_focus() {
        let mut live = window();
        click(&mut live, HINT);
        let _ = live.app.update(Message::OpenSettings);
        live.frame();
        let _ = live.app.update(Message::CloseSettings);
        live.frame();
        assert!(!live.app.finding.as_ref().expect("the line").focused);
    }
}
