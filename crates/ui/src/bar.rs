//! The bottom bar, one for every screen: the search window's, the summon window's and the
//! settings screen's. Each frames its content the same way, shows the same status at its left
//! in the same place, and puts the app's own use just before what it ends with at the right.
//!
//! A screen gives the bar three parts (`bar`): what leads (the status, or the settings draft's
//! changes), a note that takes the room left and is cut to it, and the controls at the end,
//! which always keep their room.

use accesskit::Role;
use appcore::menu::Glyph;
use iced::widget::{column, container, row, tooltip, Space};
use iced::{Alignment, Color, Element, Length, Padding};

use crate::icons::{self, Dot};
use crate::tokens::{self as tk, Tokens};
use crate::view::{
    cut_text, cut_to_fit, fill, hfill, hline, icon, label, quiet_at, sans_width, tip, Cut, MARK,
};
use crate::{data, App, MenuKind, Message, SANS_SEMIBOLD};
use engine::Status;

type El<'a> = Element<'a, Message>;

/// The bar's margin at the window's left, from its edge to the status dot. The status is
/// inset by a button's padding inside it (`inset`), so that it stays put when it becomes a
/// chip.
pub(crate) fn edge(app: &App) -> f32 {
    if app.narrow() {
        tk::SPACE_LG
    } else {
        tk::SPACE_XL
    }
}

/// The bar's height, its line above included: `FOOTER`, or what its buttons need (`control`).
/// None in the search window while it is short (`App::short`), which leaves the bar out.
pub(crate) fn height(app: &App) -> f32 {
    if app.short() && !app.settings_open {
        return 0.0;
    }
    tk::FOOTER.max(control() + 1.0)
}

/// The height of the bar's buttons, and of a lead that lines up with them (`inset`): what a
/// finger needs on a touch screen, and more where the person's text does.
pub(crate) fn control() -> f32 {
    tk::sizes().target
}

/// A quiet button for words at the bar's text size (`text`), as tall as they need
/// (`control`): the bar's, and the query line's Filter.
pub(crate) fn button<'a>(t: Tokens, content: impl Into<El<'a>>, on: bool, msg: Message) -> El<'a> {
    quiet_at(t, content, on, msg, control())
}

/// The bar's text size: captions, the person's text size with them.
pub(crate) fn text() -> f32 {
    tk::sizes().caption
}

/// The size of the marks beside the bar's words (the status dot, a menu's arrow): `MARK`,
/// growing with the text.
pub(crate) fn mark() -> f32 {
    (MARK * text() / tk::MEASURED_AT).round().max(MARK)
}

/// `content` padded as a quiet button pads its label, and as tall: a lead that is not a
/// button lines up with one that is.
pub(crate) fn inset<'a>(content: impl Into<El<'a>>) -> El<'a> {
    container(content)
        .height(control())
        .padding([0.0, tk::SPACE_MD])
        .align_y(Alignment::Center)
        .into()
}

/// The bar: `lead` at the left, then `note` in the room left over (cut to it, so that the
/// controls in `end` always show whole), the app's own use where there is `room_for_use`, and
/// `end`.
pub(crate) fn bar<'a>(
    app: &'a App,
    lead: Vec<El<'a>>,
    note: Option<El<'a>>,
    end: Vec<El<'a>>,
    room_for_use: bool,
) -> El<'a> {
    let t = app.tokens;
    let narrow = app.narrow();
    let mut r = row(lead).align_y(Alignment::Center);
    r = match note {
        Some(n) => r.push(container(n).width(Length::Fill).clip(true)),
        None => r.push(hfill()),
    };
    let used = crate::usage::readout(app).filter(|_| room_for_use);
    let r = r.extend(used).extend(end);
    column![
        hline(t.divider, 1.0),
        fill(
            container(r.spacing(if narrow { tk::SPACE_MD } else { tk::SPACE_LG }))
                .height(height(app) - 1.0)
                .padding(Padding {
                    left: edge(app) - tk::SPACE_MD,
                    right: tk::SPACE_MD,
                    ..Padding::ZERO
                })
                .align_y(Alignment::Center),
            t.ground
        )
        .width(Length::Fill)
    ]
    .into()
}

/// A note for the bar, in `ink`.
pub(crate) fn note<'a>(words: String, ink: Color) -> El<'a> {
    label(words, text(), ink).into()
}

/// A note for the bar, in `ink`, cut to the room the bar leaves it and then whole in its
/// tooltip.
pub(crate) fn cut_note<'a>(t: Tokens, words: String, ink: Color) -> El<'a> {
    cut_to_fit(t, words, text(), ink, Cut::End, tooltip::Position::Top)
}

/// The widest the roots are shown in the status, so that many or long ones leave the rest of
/// the bar its room.
const ROOTS_W: f32 = 240.0;

/// The roots in a word or two: "Home", or the folder names.
pub(crate) fn roots_label(app: &App) -> String {
    let home = oskit::dirs::home();
    app.engine
        .roots()
        .iter()
        .map(|p| crate::status::place_name(p, home.as_deref()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The index's state: its dot, the dot's colour, the words, and why, where there is more
/// to say than fits.
pub(crate) fn state(app: &App) -> (Dot, Color, String, Option<String>) {
    let t = app.tokens;
    let (dot, ink, why) = match &app.status {
        Status::Idle => (Dot::Offline, t.offline, None),
        Status::Indexing(_) | Status::CatchingUp(_) => (Dot::Busy, t.busy, None),
        Status::Ready { unsaved, .. } => (Dot::Live, t.live, unsaved.clone()),
        Status::ReadOnly(m) => (Dot::Offline, t.offline, Some(m.clone())),
        Status::Failed(m) => (Dot::Offline, t.danger, Some(m.clone())),
    };
    let words = crate::status::state_words(&app.status, app.reading);
    (dot, ink, words, why)
}

/// The status's words: the state, after what is indexed in a wide window.
pub(crate) fn words(app: &App, state: String) -> String {
    if app.narrow() {
        state
    } else {
        let roots = roots_label(app);
        let roots = cut_text(&data::shown(&roots), ROOTS_W, Cut::End, |s| {
            sans_width(s, text())
        });
        format!("{roots} \u{b7} {state}")
    }
}

/// Whether a walk runs, so that a chosen speed shows on the status.
pub(crate) fn walking(app: &App) -> bool {
    app.walking()
}

/// The index's status, the same on every screen: the dot, what
/// is indexed in a wide window, and its state in words, never colour alone. It is a chip that
/// opens the status panel (`status`), which offers the indexing speed while a walk runs.
pub(crate) fn status(app: &App) -> El<'_> {
    status_with(app, Some(words(app, state(app).2)))
}

/// The status, with its words (`words`) and a chosen speed or (in a bar too narrow for them:
/// large text on a phone) the dot alone; its panel says them.
pub(crate) fn status_with(app: &App, said: Option<String>) -> El<'_> {
    let t = app.tokens;
    let (d, c, _, why) = state(app);
    let with_words = said.is_some();
    let mut inner = row![icon(icons::dot(d, c), mark())]
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center);
    if let Some(said) = said {
        inner = inner.push(label(said, text(), t.ink_muted));
    }
    // A chip that opens the status panel (`status`); while a walk runs, a speed chosen
    // there shows on it.
    let speed = app.engine.speed();
    if with_words && walking(app) && speed != engine::Speed::Auto {
        inner = inner.push(label(speed.label(), text(), t.ink).font(SANS_SEMIBOLD));
    }
    let inner = inner.push(icon(icons::chevron(t.ink_muted), mark()));
    let open = app
        .menu
        .as_ref()
        .is_some_and(|m| m.kind == MenuKind::Status);
    let status = button(t, inner, open, Message::OpenMenu(MenuKind::Status));
    // Roots cut to `ROOTS_W` are whole in the tooltip.
    let roots = (with_words && !app.narrow())
        .then(|| data::shown(&roots_label(app)).into_owned())
        .filter(|r| sans_width(r, text()) > ROOTS_W);
    let more = match (roots, why) {
        (Some(roots), Some(why)) => Some(format!("{roots}. {why}")),
        (roots, why) => roots.or(why),
    };
    match more {
        Some(why) => tip(
            t,
            // A screen reader reads it as a button, by its words and then the tip's.
            crate::a11y::tipped(status, data::shown(&why).into_owned()),
            data::shown(&why).into_owned(),
            tooltip::Position::Top,
        ),
        None => status,
    }
}

/// From this width the bars that do not measure their parts (disk space, processes) have room for
/// the app's own use beside everything else.
pub(crate) const USE_FROM: f32 = 1040.0;

/// The words of the button that opens Settings.
const SETTINGS: &str = "Settings";

/// The button that opens Settings, in sight on every screen rather than only in the menu of
/// what the window does: a gear, and its word where there is room for it (`worded`).
pub(crate) fn settings<'a>(app: &App, worded: bool) -> El<'a> {
    let t = app.tokens;
    let gear = icon(icons::glyph(Glyph::Settings, t.ink), gear());
    let inner = row![gear]
        .extend(worded.then(|| label(SETTINGS, text(), t.ink).into()))
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center);
    let open = button(t, inner, false, Message::OpenSettings);
    let open = crate::a11y::named(open, Role::Button, SETTINGS);
    tip(t, open, "Settings  Ctrl ,", tooltip::Position::Top)
}

/// How wide `settings` is, without and with its word.
pub(crate) fn settings_width() -> (f32, f32) {
    let bare = 2.0 * tk::SPACE_MD + gear();
    (bare, bare + tk::SPACE_SM + sans_width(SETTINGS, text()))
}

/// The size of the gear in `settings`: larger than the bar's other marks, as it can stand alone.
fn gear() -> f32 {
    tk::ICON.max(mark())
}

/// A thin upright line between groups of controls at the bar's end.
pub(crate) fn rule<'a>(app: &App) -> El<'a> {
    fill(Space::new().width(1).height(tk::ICON), app.tokens.hairline).into()
}
