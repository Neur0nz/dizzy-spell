//! What shows of the running programs, in place of results, and the bottom bar under them.

use super::*;
use crate::ease::Eases;
use crate::tokens as tk;
use crate::view::{
    cut_label, file_icon, hline, icon, key_hint, label, mid, sans_width, thin_bar, thin_scrollable,
    Cut,
};
use crate::{icons, styles};
use accesskit::Role;
use appcore::procs::share;
use iced::widget::{button, column, container, mouse_area, row, scrollable, tooltip, Space};
use iced::{Alignment, Element, Length, Padding};

type El<'a> = Element<'a, Message>;

/// The titles over the list, their line included.
pub const HEADS: f32 = tk::CONTROL + 1.0;
/// The mark that shows each process of a program.
const OPENS: f32 = 16.0;
/// How far those sit in.
const INDENT: f32 = 18.0;
const MEMORY_W: f32 = 76.0;
const CPU_W: f32 = 56.0;
const GAP: f32 = tk::SPACE_LG;
/// The arrow beside the title the list is ordered by.
const ARROW: f32 = 12.0;
/// Less room than this for what tells a program from others says nothing.
const ABOUT_LEAST: f32 = 72.0;
/// From this width the bar has room for how busy the computer is.
const TOTALS_FROM: f32 = 660.0;

pub fn view<'a>(app: &'a App, w: &'a Window) -> El<'a> {
    let (t, s) = (app.tokens, tk::sizes());
    let lines = w.list.lines();
    if lines.is_empty() {
        let ink = t.ink_muted;
        let words = match (&w.trouble, w.list.is_read()) {
            (Some(why), _) => format!("{why}."),
            (None, true) if w.using.is_some() && !w.list.searches() => {
                "No program that your account can see has this file open.".into()
            }
            (None, true) => "No running program matches.".into(),
            (None, false) if w.slow => "Looking for what has this file open\u{2026}".into(),
            // It takes a few milliseconds: words for it would only flash.
            (None, false) => String::new(),
        };
        let words = container(label(words, s.body, ink)).padding([tk::SPACE_LG, tk::SPACE_XL]);
        return words.width(Length::Fill).height(Length::Fill).into();
    }
    // As the rows of results: their fill stands off the window's edge.
    let inner = app.width - 2.0 * (tk::SPACE_MD + tk::ROW_PAD) - styles::THUMB;
    let selected = w.list.selected().map(|(at, _)| at);
    let line = move |i: usize| line_row(t, w, &lines[i], selected == Some(i), inner);
    let shown = crate::tall::rows(
        s.row.to_bits().into(),
        lines.len(),
        0.0,
        move |_| s.row,
        line,
    );
    let shown = container(shown).padding(Padding::ZERO.right(styles::THUMB));
    let list = thin_scrollable(t, shown)
        .direction(scrollable::Direction::Vertical(thin_bar(styles::THUMB)))
        .id(app.programs_id())
        .width(Length::Fill)
        .height(Length::Fill)
        .on_scroll(|v| {
            w.scroll.set(v.absolute_offset().y);
            Message::Noop
        });
    let list = mouse_area(list).on_move(|_| {
        w.pointed.set(Some(Instant::now()));
        Message::Noop
    });
    let list = crate::quiet::quiet(list, |m| !matches!(m, Message::Noop));
    let list = crate::a11y::list(list, "Running programs");
    let list = crate::quiet::height_check(list, w.height, |size| say(Msg::Height(size)));
    let titles = container(titles(app, w))
        .height(tk::CONTROL)
        .padding(Padding::from([0.0, tk::ROW_PAD]).right(tk::ROW_PAD + styles::THUMB));
    container(column![titles, hline(t.divider, 1.0), list])
        .padding([0.0, tk::SPACE_MD])
        .into()
}

fn columns<'a>(name: El<'a>, memory: El<'a>, cpu: El<'a>) -> El<'a> {
    let end = |c: El<'a>, w: f32| container(c).width(w).align_x(Alignment::End);
    row![
        container(name).width(Length::Fill).clip(true),
        end(memory, MEMORY_W),
        end(cpu, CPU_W)
    ]
    .spacing(GAP)
    .align_y(Alignment::Center)
    .into()
}

fn titles<'a>(app: &App, w: &Window) -> El<'a> {
    let t = app.tokens;
    let order = w.list.order();
    let title = |by: By| -> El<'a> {
        let on = order.by == by;
        let words = iced::widget::text(by.title())
            .size(tk::sizes().caption)
            .font(crate::sans());
        let mark = on.then(|| {
            let mark = if order.descends() {
                icons::down
            } else {
                icons::up
            };
            icon(mark(t.ink), ARROW)
        });
        let r = match by {
            By::Name => row![words].extend(mark),
            _ => row![].extend(mark).push(words),
        };
        let b = button(mid(r.spacing(tk::SPACE_XXS).align_y(Alignment::Center)))
            .height(tk::CONTROL)
            .padding(0)
            .on_press(say(Msg::Sort(by)))
            .style(styles::title(t, on, false));
        let spoken = match on {
            true => format!("{}, the list is ordered by it", by.title()),
            false => format!("Order by {}", by.title()),
        };
        crate::a11y::named(b, Role::Button, spoken)
    };
    columns(title(By::Name), title(By::Memory), title(By::Cpu))
}

fn line_row<'a>(t: Tokens, w: &'a Window, l: &'a Line, selected: bool, room: f32) -> El<'a> {
    let s = tk::sizes();
    let indent = if l.under() { INDENT } else { 0.0 };
    let opens: El = match l.open {
        Some(open) => {
            let mark = if open {
                icons::chevron
            } else {
                icons::chevron_right
            };
            let b = button(container(icon(mark(t.ink_muted), 10.0)).center(OPENS))
                .padding(0)
                .on_press(say(Msg::Toggle(l.key.clone())))
                .flat_eased(t, tk::RADIUS_SM, false);
            let what = if open { "Hide" } else { "Show" };
            crate::a11y::named(
                b,
                Role::Button,
                format!("{what} each process of {}", l.name),
            )
        }
        None => Space::new().width(OPENS).into(),
    };
    let mut left = room - MEMORY_W - CPU_W - 2.0 * GAP - indent - OPENS - s.icon - 2.0 * GAP;
    let mut name = row![Space::new().width(indent), opens, picture(t, w, l)]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center);
    let at = tooltip::Position::Top;
    let own = sans_width(&l.name, s.body).min((left * 0.7).max(0.0));
    name = name.push(cut_label(
        t,
        &l.name,
        s.body,
        t.ink,
        false,
        own,
        Cut::End,
        at,
    ));
    left -= own + tk::SPACE_MD;
    if l.count > 1 {
        let count = group(l.count as u64);
        let wide = sans_width(&count, s.caption) + 2.0 * tk::SPACE_SM;
        left -= wide + tk::SPACE_MD;
        name = name.push(
            container(label(count, s.caption, t.ink_muted))
                .padding([0.0, tk::SPACE_SM])
                .style(styles::bar(t.surface_sunken, tk::RADIUS_SM)),
        );
    }
    let quiet = if selected { t.ink_muted } else { t.ink_faint };
    let (words, ink) = match l.asked {
        Some(Asked::Closing) => ("Closing\u{2026}".to_string(), t.ink_muted),
        Some(Asked::StillOpen) => ("Still open".to_string(), t.ink_muted),
        // One of several goes by its number.
        None if l.under() => {
            let pid = l.pid.map(|n| n.to_string()).unwrap_or_default();
            (format!("{pid}  {}", l.about), quiet)
        }
        None => (l.about.clone(), quiet),
    };
    if left >= ABOUT_LEAST {
        name = name.push(cut_label(
            t,
            &words,
            s.caption,
            ink,
            false,
            left,
            Cut::Middle,
            at,
        ));
    }
    let cpu = l.cpu.map(share).unwrap_or_default();
    let faint = |n: bool| if n { t.ink_faint } else { t.ink };
    let content = columns(
        name.into(),
        label(data::size(l.memory), s.caption, faint(l.memory == 0)).into(),
        label(cpu.clone(), s.caption, faint(l.cpu == Some(0))).into(),
    );
    let b = button(mid(content))
        .height(s.row)
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press(say(Msg::Row(l.key.clone())))
        .flat_row(t, tk::RADIUS_MD, selected);
    let b = crate::a11y::selectable(b, selected, move || spoken(l));
    mouse_area(b)
        .on_right_press(say(Msg::RowMenu(l.key.clone())))
        .into()
}

/// A line as a screen reader reads it: "firefox, 12 processes, 1.2 GB, CPU 3%,
/// /usr/lib/firefox/firefox".
fn spoken(l: &Line) -> String {
    let mut said = vec![l.name.clone()];
    match (l.count, l.pid) {
        (1, Some(pid)) if l.under() => said.push(format!("process {pid}")),
        (1, _) => {}
        (n, _) => said.push(counted(n as u64, "process")),
    }
    said.push(data::size(l.memory));
    said.extend(l.cpu.map(|c| format!("CPU {}", share(c))));
    said.extend(l.asked.map(|a| match a {
        Asked::Closing => "closing".to_string(),
        Asked::StillOpen => "still open".to_string(),
    }));
    if !l.about.is_empty() {
        said.push(l.about.clone());
    }
    said.join(", ")
}

/// The program's own icon: on Linux its app's, as only a launcher names one there.
fn picture<'a>(t: Tokens, w: &Window, l: &Line) -> El<'a> {
    let exe = l.exe.as_deref();
    let size = tk::sizes().icon;
    let launcher = || {
        let name = exe?.file_name()?.to_string_lossy();
        w.launchers.get(&*name)
    };
    match (exe, launcher()) {
        (_, Some(launcher)) => file_icon(t, launcher, false, "desktop"),
        (Some(exe), None) if cfg!(windows) => file_icon(t, exe, false, "exe"),
        _ => icon(icons::glyph(Glyph::Programs, t.ink_muted), size),
    }
}

/// The bar: how much runs and how busy the computer is, what was just done, and what Enter does.
pub fn footer<'a>(app: &'a App, w: &'a Window) -> El<'a> {
    use crate::bar;
    let (t, c) = (app.tokens, bar::text());
    let mut lead = vec![bar::status_with(app, None)];
    if let Some((cpu, (used, all))) = w.list.total() {
        let (processes, _) = w.list.shown();
        let mut say = |words: String| lead.push(label(words, c, t.ink_muted).into());
        say(match processes {
            1 => "1 process".into(),
            n => format!("{} processes", group(n as u64)),
        });
        if app.width >= TOTALS_FROM {
            if let Some(cpu) = cpu {
                say(format!("CPU {}", share(cpu)));
            }
            say(format!(
                "Memory {} of {}",
                data::size(used),
                data::size(all)
            ));
        }
    }
    if let Some(why) = w.trouble.as_ref().filter(|_| w.list.is_read()) {
        lead.push(label(format!("Not up to date. {why}"), c, t.danger).into());
    }
    let note = crate::view::notice(app, (app.width * 0.4).max(120.0));
    let act = |words, keys, msg| {
        let keys = key_hint(t, keys).filter(|_| app.width >= TOTALS_FROM);
        let r = row![label(words, c, t.ink).font(SANS_SEMIBOLD)];
        let r = r.extend(keys).spacing(tk::SPACE_SM);
        bar::button(t, r.align_y(Alignment::Center), false, msg)
    };
    let mut end = Vec::new();
    let enter = match w.closes() {
        true => Some("Close"),
        // Of the program selected.
        false => w.list.selected().map(|_| "Options"),
    };
    if let Some(words) = enter {
        end.extend([act(words, "Enter", say(Msg::Enter)), bar::rule(app)]);
    }
    if !app.phone() {
        end.push(bar::settings(app, app.width >= TOTALS_FROM));
    }
    let actions = Message::OpenMenu(MenuKind::Actions);
    end.push(act("Actions", "Ctrl K", actions));
    bar::bar(app, lead, note, end, app.width >= bar::USE_FROM)
}
