//! The status panel: the index, its places, and what the app takes.

use super::*;
use iced::widget::column;

/// The status panel's width.
pub(crate) const STATUS_W: f32 = 480.0;

/// The status panel's body, above the speeds (`status`): while a walk runs (a share's rescan
/// too), how it goes; then the places with their entries and freshness, and the folders that
/// could not be read; then how the index is held and the app's own use. `inside` is its width;
/// as a phone's `sheet` it may reach up to the query line.
pub(crate) fn status_panel<'a>(app: &'a App, t: Tokens, inside: f32, sheet: bool) -> El<'a> {
    use crate::status as st;
    let sz = tk::sizes();
    let pad = [0.0, tk::SPACE_MD];
    let note = |s: String| {
        container(
            text(s)
                .size(sz.caption)
                .color(t.ink_muted)
                .font(sans())
                .wrapping(Wrapping::WordOrGlyph),
        )
        .padding(pad)
        .width(Length::Fill)
    };
    let heading = |s: &'a str| {
        container(label(s, sz.caption, t.ink_faint))
            .padding(Padding {
                left: tk::SPACE_MD,
                right: tk::SPACE_MD,
                top: tk::SPACE_SM,
                bottom: tk::SPACE_XS,
            })
            .width(Length::Fill)
    };
    let empty = st::Panel::default();
    let panel = app.status_panel.as_ref().unwrap_or(&empty);
    let o = &panel.overview;
    let mut c = column![].spacing(tk::SPACE_XS);

    // What the engine is doing, in a line, then the walk.
    let head = match &app.status {
        Status::Idle => "Not read yet".to_string(),
        Status::Indexing { .. } | Status::CatchingUp { .. } => {
            let verb = if matches!(app.status, Status::Indexing { .. }) {
                "Reading"
            } else {
                "Catching up"
            };
            format!("{verb} \u{b7} {}", app.walk_line())
        }
        Status::Ready { entries, unsaved } => {
            let mut s = format!("Live \u{b7} {} entries", group(*entries));
            if let Some(why) = unsaved {
                s.push_str(&format!(" \u{b7} changes not saved: {why}"));
            }
            s
        }
        Status::ReadOnly(m) => format!("As last saved \u{b7} {m}"),
        Status::Failed(m) => format!("Stopped \u{b7} {m}"),
    };
    c = c.push(
        container(
            text(data::shown(&head).into_owned())
                .size(sz.body)
                .color(t.ink)
                .font(SANS_SEMIBOLD)
                .wrapping(Wrapping::WordOrGlyph),
        )
        .padding([tk::SPACE_SM, tk::SPACE_MD]),
    );
    // Any walk: the first index or catching up, which the head line names, or one behind the
    // live index (a share's rescan), which it does not.
    if let Some(w) = &o.walk {
        if !app.walking() {
            c = c.push(note(st::background_walk_words(w)));
        }
        c = c.push(note(st::limit_words(w)));
        c = c.push(note(st::threads_words(w)));
    }

    // The places.
    c = c.push(hline(t.divider, 1.0));
    c = c.push(heading("Places"));
    let home = oskit::dirs::home();
    let lines = st::places(
        &app.engine.roots(),
        home.as_deref(),
        &app.status,
        panel,
        std::time::Instant::now(),
    );
    let touch = crate::system::touch();
    // On a phone as wide as the longest count, at the person's text size.
    let digits = |l: &st::PlaceLine| l.count.map_or(1, |n| group(n).chars().count());
    let widest = lines.iter().map(digits).max().unwrap_or(0) as f32;
    let count_w = if touch {
        (widest * MONO_EM * sz.caption).ceil() + COL_GAP
    } else {
        84.0
    };
    let name_w = if touch {
        (inside - count_w - 2.0 * tk::SPACE_MD).floor()
    } else {
        (inside * 0.28).floor()
    };
    let fresh_w = (inside - name_w - count_w - 2.0 * tk::SPACE_MD - 2.0 * COL_GAP).max(60.0);
    for l in lines {
        let (dot, ink) = match l.reach {
            st::Reach::Live => (Dot::Live, t.live),
            st::Reach::Busy => (Dot::Busy, t.busy),
            st::Reach::Offline => (Dot::Offline, t.offline),
        };
        let path = crate::places::path_words(&l.path);
        let name = row![
            icon(icons::dot(dot, ink), crate::bar::mark()),
            label(
                fit_text(
                    &data::shown(&l.name),
                    name_w - crate::bar::mark() - tk::SPACE_SM,
                    sz.body
                ),
                sz.body,
                t.ink
            ),
        ]
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center);
        let count = l.count.map_or_else(|| "\u{2026}".to_string(), group);
        let count = mono(count, t.ink).size(sz.caption);
        let fresh = text(l.fresh)
            .size(sz.caption)
            .color(t.ink_muted)
            .font(sans())
            .wrapping(Wrapping::WordOrGlyph);
        let name = tip(
            t,
            container(name).width(name_w).clip(true),
            data::shown(&path).into_owned(),
            tooltip::Position::Top,
        );
        // A phone's lines have no room for three columns: how fresh it is goes under the name.
        let line: El = if touch {
            let under = Padding::ZERO.left(crate::bar::mark() + tk::SPACE_SM);
            column![
                row![name, hfill(), count].align_y(Alignment::Center),
                container(fresh).padding(under),
            ]
            .spacing(tk::SPACE_XXS)
            .into()
        } else {
            row![
                name,
                container(count).width(count_w).align_x(Alignment::End),
                container(fresh).width(fresh_w),
            ]
            .spacing(COL_GAP)
            .align_y(Alignment::Center)
            .into()
        };
        c = c.push(container(line).padding([tk::SPACE_XS, tk::SPACE_MD]));
    }
    if let Some(f) = st::full_listing_words(o) {
        c = c.push(note(format!("{f}.")));
    }
    // The folders that could not be read: how many, then the first few with why, each path
    // whole with the system's own words in its tooltip.
    if let Some(head) = st::failed_words(&o.failed) {
        c = c.push(hline(t.divider, 1.0));
        c = c.push(
            container(
                text(head)
                    .size(sz.caption)
                    .color(t.danger)
                    .font(sans())
                    .wrapping(Wrapping::WordOrGlyph),
            )
            .padding(Padding {
                left: tk::SPACE_MD,
                right: tk::SPACE_MD,
                top: tk::SPACE_SM,
                bottom: tk::SPACE_XS,
            })
            .width(Length::Fill),
        );
        let now = std::time::Instant::now();
        let why_w = (inside * 0.38).floor();
        let path_w = (inside - why_w - 2.0 * tk::SPACE_MD - COL_GAP).max(60.0);
        for f in o.failed.folders.iter().take(st::FAILED_SHOWN) {
            let path = data::shown(&crate::places::path_words(&f.path)).into_owned();
            let shown = data::ltr_path(&fit_text(&path, path_w, sz.caption)).into_owned();
            let line = row![
                tip(
                    t,
                    container(label(shown, sz.caption, t.ink))
                        .width(path_w)
                        .clip(true),
                    format!("{path}\n{}", data::shown(&f.error)),
                    tooltip::Position::Top,
                ),
                container(label(st::failure_words(f, now), sz.caption, t.ink_muted))
                    .width(why_w)
                    .clip(true),
            ]
            .spacing(COL_GAP)
            .align_y(Alignment::Center);
            c = c.push(container(line).padding([2.0, tk::SPACE_MD]));
        }
        let more = o.failed.total().saturating_sub(st::FAILED_SHOWN as u64);
        if more > 0 {
            c = c.push(note(format!("and {} more", group(more))));
        }
    }

    // How the index is held, and what the app uses. On a phone these are details few want,
    // folded under a line that opens them.
    c = c.push(hline(t.divider, 1.0));
    let folded = touch && !app.live_details;
    if touch {
        let open = app.live_details;
        c = c.push(
            button(mid(row![
                label("Details", sz.caption, t.ink_muted),
                hfill(),
                icon(
                    if open {
                        icons::chevron(t.ink_muted)
                    } else {
                        icons::chevron_right(t.ink_muted)
                    },
                    crate::bar::mark()
                ),
            ]
            .align_y(Alignment::Center)))
            .width(Length::Fill)
            .height(tk::sizes().row)
            .padding([0.0, tk::SPACE_MD])
            .on_press(Message::LiveDetails(!open))
            .flat_eased(t, tk::RADIUS_SM, false),
        );
    } else {
        c = c.push(heading("Index"));
    }
    let key_w = (sans_width("Whole app", sz.caption) * 1.05)
        .max(inside * 0.28)
        .ceil();
    let pair = |k: &'a str, v: String| {
        row![
            container(label(k, sz.caption, t.ink_muted)).width(key_w),
            text(v)
                .size(sz.caption)
                .color(t.ink)
                .font(sans())
                .wrapping(Wrapping::WordOrGlyph),
        ]
        .spacing(COL_GAP)
        .padding(pad)
    };
    if !folded {
        c = c.push(pair("Storage", st::storage_words(&o.storage)));
        let cost = st::cost_words(o, app.usage.and_then(|u| u.disk));
        if !cost.is_empty() {
            c = c.push(pair("Size", cost));
        }
        if let Some(u) = app.usage {
            let w = crate::usage::words(&u);
            if !w.is_empty() {
                c = c.push(pair("Whole app", w));
            }
        }
    }
    let mut c = c.padding(Padding {
        bottom: tk::SPACE_SM,
        ..Padding::ZERO
    });
    if app.walking() {
        c = c.push(hline(t.divider, 1.0));
    }
    // Taller than the window allows: it scrolls.
    let around = if sheet {
        // Under the query line, which stays in sight above a sheet.
        query_height(app) + SHEET_GRIP + 2.0 * MENU_FRAME
    } else {
        crate::bar::height(app) + 3.0 * tk::SPACE_MD + 2.0 * MENU_FRAME
    };
    let room = (app.height
        - around
        - if app.walking() {
            menu_group() + 3.0 * menu_entry()
        } else {
            0.0
        })
    .max(120.0);
    let all = scrollable(c)
        .direction(scrollable::Direction::Vertical(
            thin_bar(MENU_BAR).margin(1),
        ))
        .style(styles::scroll_over(t));
    let all = if sheet {
        crate::touch::pan_sheet(all)
    } else {
        crate::touch::pan(all)
    };
    container(all).max_height(room).into()
}
