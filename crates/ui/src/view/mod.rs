//! The main window: the query line, one quiet list of results, the preview pane
//! beside it (or over it in a narrow window), and the bottom bar. Menus open over the window.

mod empty;
mod find_line;
mod footer;
mod header;
mod home;
mod kit;
mod menu;
#[cfg(test)]
mod numbers;
mod pane;
mod paper;
mod plain;
mod preview;
mod query;
#[cfg(test)]
mod resizing;
mod results;
mod rows;
mod status;
#[cfg(test)]
pub(crate) mod testing;

use iced::mouse::Interaction;
use iced::widget::text::{Span, Wrapping};
use iced::widget::{
    button, column, container, markdown, mouse_area, rich_text, row, scrollable, span, stack, svg,
    text, tooltip, Space,
};
use iced::{Alignment, Color, Element, Length, Padding, Vector};

use crate::data::{self, Item};
use crate::ease::Eases;
use crate::fileicons::{self, Native};
use crate::fit;
use crate::icons::{self, Dot};
use crate::list;
use crate::preview::{Body, Preview};
use crate::styles;
use crate::tokens::{self as tk, Shade, Tokens};
use crate::{
    counted, group, sans, App, Glyph, Grip, Home, MenuKind, Message, RowAt, Top, MONO,
    SANS_SEMIBOLD,
};
use accesskit::Role;
use appcore::columns::{Cell, Column, Kind, Layout};
use engine::Status;
use unicode_segmentation::UnicodeSegmentation;

use empty::{empty_state, read_in_short, read_so_far};
#[cfg(test)]
use footer::footer_fit;
pub(crate) use footer::notice;
#[cfg(test)]
pub(crate) use footer::result_count;
#[cfg(test)]
use footer::FooterFit;
use footer::{footer, message, order_left};
pub(crate) use header::columns_menu;
use header::{header, landing_line};
pub(crate) use home::{files_banner, home_height, slow_height};
use home::{home, pick_banner, slow_banner};
pub(crate) use kit::*;
use menu::{menu_entry, menu_group, with_menu, MENU_BAR, MENU_FRAME, SHEET_GRIP};
pub(crate) use menu::{menu_entry_span, menu_list_room, sheet, sheet_title};
pub(crate) use pane::float_width;
pub(crate) use pane::FLOAT_LIST_MIN;
use pane::{open_word, pane, pane_edge, shares, SHARE, SHOW_IN_FOLDER};
use plain::{ext_of, plain_room, plain_row, Place, Plain};
use preview::preview_box;
pub(crate) use preview::Marks;
pub(crate) use preview::{all_in_markdown, texts_in_markdown};
use query::query_height;
pub(crate) use query::{query_line, results_top, under_query, SUMMON_EDGE};
pub(crate) use results::{
    above_list, heading_height, lead_height, list_plenty, over_empty, row_width, top_hit_place,
};
use results::{or_empty, results, results_word};
#[cfg(test)]
use rows::result_row;
#[cfg(test)]
use rows::SELECTED_MARK;
use rows::{
    big_icon, edge, long_date, result_row_with, row_button, short_date, spoken, with_edge,
    with_mark, words_label, Look, SIZE_W,
};
pub(crate) use rows::{natural_width, short_row, COL_GAP, SHORT_BELOW};
use status::{status_panel, STATUS_W};

type El<'a> = Element<'a, Message>;

/// The query line's and the footer's margin at the window's left edge.
const EDGE: f32 = tk::SPACE_XL;
// TODO(tokens): a type size under CAPTION for tags ("EN" over the query).
const TAG: f32 = 10.0;

pub fn view(app: &App) -> El<'_> {
    // As the summon window shows, its content comes in from the bare surface: a veil of the
    // surface colour over it clears (`motion::APPEAR`). It takes no input. The page is always
    // the stack's first layer, so its widgets keep their state when the veil goes.
    //
    // On a phone, the page stays above the soft keyboard (`softkeys`). It is wrapped whether
    // or not the keyboard shows, so that its widgets (the query being typed in, the list's
    // scroll) keep their state as the keyboard comes and goes.
    let above = container(window(app)).padding(Padding {
        bottom: app.keyboard,
        ..Padding::ZERO
    });
    let mut page = stack![above];
    if let Some(line) = landing_line(app) {
        page = page.push(line);
    }
    if app.motion.appear.moving(app.now) {
        let veil = 1.0 - app.motion.appear.at(app.now);
        page = page.push(fill(
            Space::new().width(Length::Fill).height(Length::Fill),
            Color {
                a: veil,
                ..app.tokens.surface
            },
        ));
    }
    crate::tip::watched(page)
}

/// The window's page: settings, or the search with its list, pane, menus and bars.
fn window(app: &App) -> El<'_> {
    crate::startup::mark("first_view");
    if app.settings_open && !app.summon {
        let settings = with_menu(app, crate::settings::view(app), tk::QUERY_LINE);
        return crate::pointed::pointed(settings, Message::RightPress).into();
    }
    if let Some(w) = &app.space {
        let page = with_menu(app, crate::space::view(app, w), query_height(app));
        return crate::pointed::pointed(page, Message::RightPress).into();
    }
    let t = app.tokens;
    let narrow = app.narrow();
    // The list is the first cell or layer whether or not the pane shows, so that its rows keep
    // their state (their laid-out text) as the pane comes and goes.
    let body: El = if let Some(p) = &app.procs {
        crate::procs::view(app, p)
    } else if !narrow {
        let beside = app.pane_beside();
        let edge = beside.map(|_| pane_edge(app));
        let pane = beside.map(|w| {
            container(
                container(pane(app))
                    .width(app.pane_width())
                    .height(Length::Fill),
            )
            .width(w)
            .height(Length::Fill)
            .clip(true)
            .into()
        });
        row![
            container(results(app, app.list_width())).width(Length::Fill),
            or_empty(edge),
            or_empty(pane),
        ]
        .into()
    } else if app.pane_over() && app.paged() {
        // Over the whole width, a phone's, it is a page of its own in place of the list.
        let page = fill(pane(app), t.surface)
            .width(Length::Fill)
            .height(Length::Fill);
        // The page keeps its place in the tree, the stack's second layer, whether or not
        // Android's back gesture draws it aside (`backswipe`): iced matches widgets to
        // their state by place, and the page's scroll positions would go back to the top
        // as a swipe starts and again when it is let go short. Under it, the list it goes
        // back to shows only during the swipe; otherwise a space takes its place, so the
        // list is not laid out and drawn behind the page. (The list keeps no state of its
        // own in the tree that a swipe would lose: where it is scrolled is the app's.)
        let (under, page): (El, El) = match app.back {
            Some((progress, from_left)) => {
                let (scale, shift) = crate::backswipe::Back::shape(progress, from_left, app.width);
                // A float with no shift draws in place, unscaled: a hair's shift keeps
                // it floating from the gesture's first step. A float has no state of its
                // own: in the tree it is the page.
                let shift = if shift == 0.0 { 0.01 } else { shift };
                let page = iced::widget::float(page)
                    .scale(scale)
                    .translate(move |_, _| Vector::new(shift, 0.0))
                    .style(move |_| iced::widget::float::Style {
                        shadow: iced::Shadow {
                            color: Color {
                                a: if t.dark { 0.5 } else { 0.16 },
                                ..Color::BLACK
                            },
                            offset: Vector::new(0.0, 2.0),
                            blur_radius: 16.0,
                        },
                        shadow_border_radius: tk::RADIUS_MD.into(),
                    });
                (results(app, app.width), page.into())
            }
            None => (
                Space::new().width(Length::Fill).height(Length::Fill).into(),
                page.into(),
            ),
        };
        stack![under, page].into()
    } else {
        let list = app.list_width();
        let mut layers = stack![container(results(app, list)).max_width(list)];
        if app.pane_over() {
            // Under 900px the preview lies over the list, at the right. A press on it is not one
            // on what it covers.
            let over = row![
                fill(Space::new().width(1).height(Length::Fill), t.divider),
                fill(pane(app), t.surface)
                    .width(Length::Fill)
                    .height(Length::Fill),
            ];
            layers = layers.push(
                container(iced::widget::opaque(over.width(float_width(app))))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::End),
            );
        }
        layers.into()
    };

    let window = fill(
        column![
            query_line(app),
            under_query(app),
            files_banner(app),
            pick_banner(app),
            stack![container(body).height(Length::Fill), or_empty(message(app))],
            slow_banner(app),
            // A short window (the soft keyboard up on a phone on its side) leaves the bar
            // out until the keyboard goes: its rows matter more while typing.
            if app.short() {
                Space::new().into()
            } else if let Some(p) = &app.procs {
                crate::procs::footer(app, p)
            } else {
                footer(app)
            },
        ],
        t.surface,
    )
    .width(Length::Fill)
    .height(Length::Fill);
    // The summon window has no title bar: a hairline marks its edge.
    let window = if app.summon {
        container(window)
            .padding(SUMMON_EDGE)
            .style(styles::window_edge(t))
    } else {
        window
    };

    crate::pointed::pointed(
        with_menu(app, window.into(), query_height(app)),
        Message::RightPress,
    )
    .dragged(app.drag.is_some())
    .into()
}
