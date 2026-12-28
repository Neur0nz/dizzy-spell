//! The look of the window's controls, in one place, from the design tokens: every button
//! here is drawn by one of these, so a change to how controls look is made once.

use iced::widget::{button, container, markdown, scrollable, text_input, toggler};
use iced::{Background, Border, Color, Padding, Theme};

use crate::tokens::{self as tk, Tokens};

/// The tint behind a quiet control: the accent tint while `on` or pressed (a press shows
/// before the click lands), the hover tint under the pointer, nothing otherwise.
pub fn tint(t: Tokens, status: button::Status, on: bool) -> Option<Background> {
    let c = match status {
        _ if on => t.spell_soft,
        button::Status::Pressed => t.spell_soft,
        button::Status::Hovered => t.hover,
        _ => return None,
    };
    Some(Background::Color(c))
}

/// A borderless control that shows only its tint: rows, menu entries, chrome buttons.
pub fn flat(t: Tokens, radius: f32, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        background: tint(t, status, on),
        text_color: t.ink,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

/// A control with an outline (`border_strong`), tinted like `flat`.
pub fn outlined(
    t: Tokens,
    radius: f32,
    on: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| button::Style {
        border: Border {
            color: t.border_strong,
            width: 1.0,
            radius: radius.into(),
        },
        ..flat(t, radius, on)(theme, status)
    }
}

/// A border of `width` in `color`, rounded by `radius`.
pub fn border(color: Color, width: f32, radius: f32) -> Border {
    Border {
        color,
        width,
        radius: radius.into(),
    }
}

/// A raised or deepened fill: `rest`, and `active` under the pointer or pressed.
fn filled(
    rest: Color,
    active: Color,
    ink: Color,
    edge: Border,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => active,
            _ => rest,
        })),
        text_color: ink,
        border: edge,
        ..Default::default()
    }
}

/// A filter token: the accent tint, deepening under the pointer (it removes itself).
pub fn chip(t: Tokens, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    filled(
        t.spell_soft,
        t.surface_sunken,
        t.ink,
        border(Color::TRANSPARENT, 0.0, radius),
    )
}

/// The count on a row that stands for several copies: outlined too, as the selected row's
/// own fill is the chip's.
pub fn count_chip(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    let rim = Color {
        a: 0.6,
        ..t.border_strong
    };
    let rim = border(rim, 1.0, tk::RADIUS_SM);
    filled(t.spell_soft, t.surface_sunken, t.ink, rim)
}

/// Text that acts like a link: faint, the accent under the pointer.
pub fn link(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        text_color: match status {
            button::Status::Hovered | button::Status::Pressed => t.spell,
            _ => t.ink_faint,
        },
        ..Default::default()
    }
}

/// The ink of a title that is dragged, in the place it leaves. (Mixed, not clear: an icon is
/// drawn in a solid colour.)
pub fn faded(t: Tokens) -> Color {
    crate::motion::mix(t.surface_raised, t.ink, 0.4)
}

/// A column's title: in full ink while the results are ordered by it, or under the pointer, and
/// `faded` while it is dragged.
pub fn title(
    t: Tokens,
    on: bool,
    lifted: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        text_color: match status {
            _ if lifted => faded(t),
            _ if on => t.ink,
            button::Status::Hovered | button::Status::Pressed => t.ink,
            _ => t.ink_muted,
        },
        ..Default::default()
    }
}

/// A tab: the chosen one tinted and outlined in the accent.
pub fn tab(t: Tokens, radius: f32, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        background: Some(Background::Color(match (on, status) {
            (true, _) => t.spell_soft,
            (_, button::Status::Hovered | button::Status::Pressed) => t.surface_sunken,
            _ => Color::TRANSPARENT,
        })),
        text_color: t.ink,
        border: border(if on { t.spell } else { Color::TRANSPARENT }, 1.0, radius),
        ..Default::default()
    }
}

/// One of several kinds, each on or off: outlined, and tinted when on.
pub fn kind(t: Tokens, radius: f32, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let rim = if on { t.spell } else { t.hairline };
    let rest = if on { t.spell_soft } else { t.surface_raised };
    filled(rest, t.surface_sunken, t.ink, border(rim, 1.0, radius))
}

/// The search glass's colours: at rest, and awake under the pointer.
pub fn glass(t: Tokens) -> (Color, Color) {
    (t.spark_strong, t.spark_lit)
}

/// A boxed text field: a hairline that turns the accent while typing goes there.
pub fn field(t: Tokens, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: Background::Color(t.surface),
        border: border(
            match status {
                text_input::Status::Focused { .. } => t.spell,
                _ => t.hairline,
            },
            1.0,
            crate::tokens::RADIUS_SM,
        ),
        icon: t.ink_muted,
        placeholder: t.ink_muted,
        value: t.ink,
        selection: t.spell_soft,
    }
}

/// A field that is part of the line it sits in (the query, a menu's search): no box.
pub fn bare_field(t: Tokens) -> text_input::Style {
    text_input::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: border(Color::TRANSPARENT, 0.0, 0.0),
        icon: t.ink_muted,
        placeholder: t.ink_faint,
        value: t.ink,
        selection: t.spell_soft,
    }
}

/// An on/off switch: the accent fill while on. Off, a filled grey track (not an outline,
/// which read as disabled) with an `ink_muted` knob: the knob keeps over 3:1 against the
/// track and the page in both themes, so the control is plainly there and plainly not the
/// accent. The pointer deepens either track. `switch::switch` draws it and slides the knob.
pub fn switch(t: Tokens, on: bool, status: toggler::Status) -> toggler::Style {
    let hover = matches!(status, toggler::Status::Hovered { .. });
    // Off is a filled grey track, not an outline, so it reads as a switch that is off
    // rather than one that is disabled. The pointer deepens the track a little.
    let (track, knob) = if on {
        (
            if hover {
                crate::motion::mix(t.spell_fill, t.on_spell, 0.12)
            } else {
                t.spell_fill
            },
            t.on_spell,
        )
    } else {
        let rest = crate::motion::mix(t.surface_sunken, t.border_strong, 0.3);
        (
            if hover {
                crate::motion::mix(t.surface_sunken, t.border_strong, 0.45)
            } else {
                rest
            },
            t.ink_muted,
        )
    };
    toggler::Style {
        background: Background::Color(track),
        background_border_width: 0.0,
        background_border_color: Color::TRANSPARENT,
        foreground: Background::Color(knob),
        foreground_border_width: 0.0,
        foreground_border_color: Color::TRANSPARENT,
        text_color: None,
        border_radius: None,
        padding_ratio: 0.2,
    }
}

/// A settings card: a group of rows on a raised fill, outlined by a hairline.
pub fn card(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.surface_raised),
        border: border(t.hairline, 1.0, crate::tokens::RADIUS_LG),
        ..Default::default()
    }
}

// Settings

/// A field whose placeholder is a hint (fainter than `field`'s, which shows a value in use).
pub fn hint_field(t: Tokens, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        placeholder: t.ink_faint,
        ..field(t, status)
    }
}

/// A card that lies over the page's own surface: the welcome, a question above the results.
pub fn banner(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.surface_raised),
        border: border(t.hairline, 1.0, crate::tokens::RADIUS_MD),
        ..Default::default()
    }
}

/// A thin bar of `c` with round ends: a progress bar's track, and what is done of it. One of
/// no colour keeps its room and draws nothing.
pub fn bar(c: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: (c.a > 0.0).then_some(Background::Color(c)),
        border: border(Color::TRANSPARENT, 0.0, radius),
        ..Default::default()
    }
}

/// The track of a segmented choice (one of a few, side by side): a sunken groove that holds
/// the options, so that they read as one control. Each option inside is a `segment`.
pub fn segments(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.surface_sunken),
        border: border(Color::TRANSPARENT, 0.0, crate::tokens::RADIUS_SM + 1.0),
        ..Default::default()
    }
}

/// A button that draws only its words' colour and `edge`: its fill is drawn under it by
/// `ease::eased`, which eases it.
pub fn words(ink: Color, edge: Border) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, _| button::Style {
        text_color: ink,
        border: edge,
        ..Default::default()
    }
}

/// A scrollbar in our colours: no rail, a hairline thumb that darkens under the pointer and
/// while held.
pub fn scroll(t: Tokens) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    move |theme, status| {
        let active = matches!(
            status,
            scrollable::Status::Hovered {
                is_vertical_scrollbar_hovered: true,
                ..
            } | scrollable::Status::Dragged {
                is_vertical_scrollbar_dragged: true,
                ..
            }
        );
        let rail = scrollable::Rail {
            background: None,
            border: border(Color::TRANSPARENT, 0.0, 0.0),
            scroller: scrollable::Scroller {
                background: Background::Color(if active { t.border_strong } else { t.hairline }),
                border: border(Color::TRANSPARENT, 0.0, THUMB_RADIUS),
            },
        };
        scrollable::Style {
            vertical_rail: rail,
            horizontal_rail: rail,
            gap: None,
            ..scrollable::default(theme, status)
        }
    }
}

/// `scroll` in a menu or another layer over the window, whose fill in the dark theme is too near
/// `hairline` for a thumb of it to show.
pub fn scroll_over(t: Tokens) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    scroll(Tokens {
        hairline: t.overlay_edge,
        ..t
    })
}

// Panels and surfaces (main window)

/// A scrollbar's thickness: the window's scrollables, the result list's own bar and the text
/// preview's (`lines`).
pub const THUMB: f32 = 6.0;
/// A thumb is a pill: half its thickness.
const THUMB_RADIUS: f32 = THUMB / 2.0;
/// The ring around a menu on the software renderer, standing in for its shadow.
pub const RING: f32 = 3.0;

/// A colour as a fill.
pub fn bg(c: Color) -> Option<Background> {
    Some(Background::Color(c))
}

/// A plain fill and nothing else: `view::fill`, the pane's edge, a slide's rule.
pub fn solid(c: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(c),
        ..Default::default()
    }
}

/// A button that draws nothing of its own: its content is its look (the "Show all" and
/// reading lines over the query, a suggestion).
pub fn bare(_: &Theme, _: button::Status) -> button::Style {
    button::Style::default()
}

/// A key cap ("Enter", "Ctrl K"): `view::kbd`.
pub fn key_cap(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.cap_bg),
        border: border(t.cap_border, 1.0, tk::RADIUS_SM),
        ..Default::default()
    }
}

/// The box a menu or the floating preview sits in: the surface and a hairline
/// (`view::raised`).
pub fn panel(t: Tokens, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.overlay),
        border: border(t.overlay_edge, 1.0, radius),
        ..Default::default()
    }
}

/// The soft shadow under a `panel`, on the GPU renderer: its own box under the panel
/// (`view::raised`). It fades with the panel (`t.overlay.a`).
pub fn panel_shadow(t: Tokens, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.overlay),
        border: border(Color::TRANSPARENT, 0.0, radius),
        shadow: iced::Shadow {
            color: Color {
                a: if t.dark { 0.5 } else { 0.16 } * t.overlay.a,
                ..Color::BLACK
            },
            offset: iced::Vector::new(0.0, 6.0),
            blur_radius: 20.0,
        },
        ..Default::default()
    }
}

/// The faint ring around a `panel` on the software renderer, `RING` wide, for depth
/// (`view::raised`). `radius` is the panel's.
pub fn panel_ring(t: Tokens, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(Color {
            a: tk::SHADOW.a * t.overlay.a,
            ..tk::SHADOW
        }),
        border: border(Color::TRANSPARENT, 0.0, radius + RING),
        ..Default::default()
    }
}

/// The summon window's edge: it has no title bar, so a hairline marks it.
pub fn window_edge(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.surface),
        border: border(t.hairline, 1.0, 0.0),
        ..Default::default()
    }
}

/// The query: a `bare_field` whose words turn faint when, as typed, they found nothing (and
/// the other keyboard layout's reading fills the list).
pub fn query_field(
    t: Tokens,
    found_nothing: bool,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, _| text_input::Style {
        value: if found_nothing { t.ink_faint } else { t.ink },
        ..bare_field(t)
    }
}

/// Filter words typed in the query: the filter tokens' fill behind them, their names in the
/// tokens' quieter ink, or, while the query finds nothing, in the faint ink the rest of it
/// takes then (`query_field`).
pub fn query_marks(t: Tokens, found_nothing: bool) -> crate::field::MarkStyle {
    crate::field::MarkStyle {
        fill: t.surface_sunken,
        names: if found_nothing {
            t.ink_faint
        } else {
            t.ink_muted
        },
    }
}

/// A keyboard layout's tag ("EN") over the query: outlined, the accent while it fills the
/// list.
pub fn layout_tag(t: Tokens, on: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: if on { bg(t.spell_soft) } else { None },
        border: border(if on { t.spell } else { t.cap_border }, 1.0, tk::RADIUS_SM),
        ..Default::default()
    }
}

/// A suggestion over the query: the accent tint on the one Tab would write.
pub fn choice(t: Tokens, on: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: if on { bg(t.spell_soft) } else { None },
        border: border(Color::TRANSPARENT, 0.0, tk::RADIUS_SM),
        ..Default::default()
    }
}

/// Selected text in a preview. It lies over the marks of the words found, which show through.
pub fn selected(t: Tokens) -> Color {
    Color { a: 0.3, ..t.spell }
}

/// A match: the soft highlight's rounding (`view::name_spans`), and in a preview a ring around the
/// one the find line is at.
pub fn hit_edge(t: Tokens, on: bool) -> Border {
    match on {
        true => border(t.spell, 1.5, tk::RADIUS_SM),
        false => border(Color::TRANSPARENT, 0.0, tk::RADIUS_SM),
    }
}

/// The result list's scrollbar thumb: `hairline`, `border_strong` while under the pointer or
/// held, as `scroll` draws the others.
pub fn thumb(t: Tokens, active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(if active { t.border_strong } else { t.hairline }),
        border: thumb_edge(),
        ..Default::default()
    }
}

/// A thumb's rounding: the text preview (`lines`) draws its own with it.
pub fn thumb_edge() -> Border {
    border(Color::TRANSPARENT, 0.0, THUMB_RADIUS)
}

/// The text preview's middle-button scroll mark (`lines`): a ring of radius `r` and its
/// fill, then the dot in it of radius `d` and its colour.
pub fn scroll_mark(t: Tokens, r: f32, d: f32) -> ((Border, Color), (Border, Color)) {
    let ring = (
        border(t.border_strong, 1.0, r),
        Color {
            a: 0.92,
            ..t.surface
        },
    );
    (ring, (border(Color::TRANSPARENT, 0.0, d), t.ink_muted))
}

/// The sunken box a preview's content scrolls in (`view::sunken`).
pub fn sunken(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.surface),
        border: border(t.divider, 1.0, tk::RADIUS_MD),
        ..Default::default()
    }
}

/// A PDF page in the preview: a divider line around it.
pub fn page_frame(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(Color::WHITE),
        border: border(t.divider, 1.0, 0.0),
        ..Default::default()
    }
}

/// Over a match on a page of a PDF, which is paper in either theme: a marker pen's yellow, with
/// the letters seen through it.
pub const PAGE_MARK: Color = Color::from_rgba(1.0, 0.80, 0.0, 0.38);

/// Code in a Markdown preview: a block a step below the page, with a hairline around it.
pub fn code_block(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: bg(t.surface_sunken),
        border: border(t.divider, 1.0, tk::RADIUS_SM),
        ..Default::default()
    }
}

/// A Markdown preview: the body face, inline code on a sunken chip, links in the accent.
pub fn markdown_text(t: Tokens) -> markdown::Style {
    markdown::Style {
        font: crate::sans(),
        inline_code_highlight: markdown::Highlight {
            background: Background::Color(t.surface_sunken),
            border: border(t.divider, 1.0, tk::RADIUS_SM),
        },
        inline_code_padding: Padding::from([tk::SPACE_XXS, tk::SPACE_XS]),
        inline_code_color: t.ink,
        inline_code_font: crate::MONO,
        // `view::Prose` draws the blocks.
        code_block_font: crate::MONO,
        link_color: t.spell,
    }
}
