//! The "Appearance" section: light or dark, the colour set, the accent, pure black, more
//! contrast, and animations. The colours themselves are `appcore::themes`.

use std::sync::LazyLock;

use appcore::themes::{Accent, Look, Set};
use iced::border::Radius;
use iced::widget::{column, row, Row};

use super::*;

/// The sets side by side, and the height of a set's picture.
const SETS_A_ROW: usize = 3;
const SAMPLE_H: f32 = 52.0;
/// A set's picture: its corners, its frame's width when it is the chosen one, and its lines.
const SAMPLE_R: f32 = 6.0;
const FRAME: f32 = 2.0;
const LINE_H: f32 = 4.0;
/// An accent's dot, and the ring around the chosen one.
const DOT: f32 = 18.0;
const DOT_RING: f32 = 2.0;

/// Every set's light and dark, for the pictures: the page is drawn again at each change.
static SETS: LazyLock<Vec<(Set, Tokens, Tokens)>> = LazyLock::new(|| {
    let side = |set: Set, dark| tk::palette(&set.tokens(dark));
    Set::ALL
        .into_iter()
        .map(|set| (set, side(set, false), side(set, true)))
        .collect()
});

fn choose(look: Look) -> Message {
    Message::Shell(ForShell::ChooseLook(look))
}

pub(super) fn section_of(app: &App) -> El<'_> {
    let t = app.tokens;
    let theming = app.theming;
    let look = theming.look;
    let theme = [
        ("System", theming.follows, None),
        ("Light", !theming.follows && !theming.dark, Some(false)),
        ("Dark", !theming.follows && theming.dark, Some(true)),
    ]
    .map(|(name, on, to)| {
        let msg = Message::Shell(ForShell::ChooseTheme(to));
        (name.to_string(), on, msg)
    });
    let rows = vec![
        padded(choice_row(t, "Theme", card_room(app), theme)),
        padded(sets(t, look)),
        padded(accents(t, look, theming.dark, card_room(app))),
        switch_row(
            t,
            "Pure black",
            "The dark theme on a black ground. Saves battery on an OLED screen.",
            String::new(),
            look.black,
            move |black| choose(Look { black, ..look }),
        ),
        switch_row(
            t,
            "More contrast",
            "Stronger text and outlines. On by itself when your system asks for it.",
            if look.system.contrast {
                "On now: your system asks for more contrast.".to_string()
            } else {
                String::new()
            },
            look.contrast,
            move |contrast| choose(Look { contrast, ..look }),
        ),
        switch_row(
            t,
            "Animations",
            "Menus, the preview pane, notices and the theme ease in over a moment. Typing and \
             results are always instant.",
            if crate::motion::system_off() {
                "Off for now: your system asks for reduced motion.".to_string()
            } else {
                String::new()
            },
            crate::motion::wanted(),
            Message::SetAnimations,
        ),
    ];
    boxed(t, section(t, Section::Look, ""), rows)
}

fn padded<'a>(row: El<'a>) -> El<'a> {
    container(row).padding([tk::SPACE_MD, 0.0]).into()
}

/// The colour sets, each a picture of its light and dark side by side over its name.
fn sets<'a>(t: Tokens, look: Look) -> El<'a> {
    let mut rows = column![label("Colours", body(), t.ink)].spacing(tk::SPACE_MD);
    for some in SETS.chunks(SETS_A_ROW) {
        let cards = some.iter().map(|&(set, light, dark)| {
            let on = set == look.set;
            let ink = if on { t.ink } else { t.ink_muted };
            let card = column![
                row![
                    sample(light, iced::border::left(SAMPLE_R)),
                    sample(dark, iced::border::right(SAMPLE_R))
                ],
                container(label(set.name(), caption(), ink)).center_x(Length::Fill),
            ]
            .spacing(tk::SPACE_XS);
            let edge = if on { t.spell } else { t.hairline };
            let framed = crate::styles::border(edge, if on { FRAME } else { 1.0 }, tk::RADIUS_MD);
            let card = container(card)
                .padding(tk::SPACE_XS)
                .style(move |_| container::Style {
                    border: framed,
                    ..Default::default()
                });
            let b = button(card)
                .width(Length::Fill)
                .padding(0.0)
                .on_press(choose(Look { set, ..look }))
                .flat_eased(t, tk::RADIUS_MD, false);
            let b = crate::a11y::choice(b, format!("{} colours", set.name()), on);
            ringed(t, tk::RADIUS_MD, b)
        });
        rows = rows.push(Row::with_children(cards).spacing(tk::SPACE_MD));
    }
    rows.into()
}

/// One side of a set: a few result rows in small, the second one selected.
fn sample<'a>(p: Tokens, corners: Radius) -> El<'a> {
    let line = |c, w: f32| {
        container(Space::new().width(w).height(LINE_H)).style(crate::styles::bar(c, LINE_H / 2.0))
    };
    let gap = tk::SPACE_XXS;
    let selected = container(row![line(p.spell, 3.0), line(p.ink, 22.0)].spacing(gap))
        .padding([gap + 1.0, gap])
        .width(Length::Fill)
        .style(crate::styles::bar(p.spell_soft, tk::RADIUS_SM));
    container(
        column![
            row![line(p.ink, 14.0), line(p.match_bg, 12.0)].spacing(gap),
            selected,
            line(p.ink_faint, 30.0),
        ]
        .spacing(tk::SPACE_XS),
    )
    .padding(tk::SPACE_SM)
    .width(Length::Fill)
    .height(SAMPLE_H)
    .clip(true)
    .style(move |_| container::Style {
        background: Some(p.surface.into()),
        border: iced::Border {
            radius: corners,
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}

/// The accents: the set's own, the system's where it has one, and a dot for each colour.
fn accents<'a>(t: Tokens, look: Look, dark: bool, room: f32) -> El<'a> {
    let mut words = row![].align_y(Alignment::Center);
    let mut dots = row![].align_y(Alignment::Center);
    let name = "Accent";
    let mut beside = sans_width(name, body()) + tk::SPACE_LG;
    for accent in Accent::ALL {
        let on = accent == look.accent;
        let msg = choose(Look { accent, ..look });
        match accent.colours() {
            Some((light, night)) => {
                let c = tk::color(if dark { night } else { light });
                let b = dot(t, c, on).on_press(msg);
                let b = crate::a11y::choice(b, format!("{} accent", accent.name()), on);
                beside += control();
                dots = dots.push(ringed(t, control() / 2.0, b));
            }
            // Offered where there is one, and shown as chosen where there no longer is.
            None if accent == Accent::System && look.system.accent.is_none() && !on => continue,
            None => {
                let ink = if on { t.ink } else { t.ink_muted };
                beside += sans_width(accent.name(), caption()) + 2.0 * tk::SPACE_MD;
                let b = quiet(t, label(accent.name(), caption(), ink), on, msg);
                let label = format!("{} accent", accent.name());
                words = words.push(crate::a11y::choice(b, label, on));
            }
        }
    }
    let name = label(name, body(), t.ink);
    if beside > room {
        column![name, words.wrap(), dots.wrap()]
            .spacing(tk::SPACE_XS)
            .into()
    } else {
        row![name, hfill(), words, dots]
            .align_y(Alignment::Center)
            .into()
    }
}

/// An accent's dot, in a button as large as the page's controls.
fn dot<'a>(t: Tokens, c: Color, on: bool) -> iced::widget::Button<'a, Message> {
    let ring = if on { t.ink } else { Color::TRANSPARENT };
    let round = DOT / 2.0 + 2.0 * DOT_RING;
    let filled =
        container(Space::new().width(DOT).height(DOT)).style(crate::styles::bar(c, DOT / 2.0));
    let ringed = container(filled)
        .padding(2.0 * DOT_RING)
        .style(move |_| container::Style {
            border: crate::styles::border(ring, DOT_RING, round),
            ..Default::default()
        });
    button(container(ringed).center(Length::Fill))
        .width(control())
        .height(control())
        .padding(0.0)
        .style(crate::styles::bare)
}
