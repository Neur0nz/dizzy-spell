//! The list of results, with the answer to a sum or the command, the other reading's rows and the
//! top hits over it, which scroll with it.

use super::*;
use crate::slots::Slots;
use iced::widget::column;
use iced::Point;

/// The widest the list gets: its widest row and the room beside it.
pub(crate) fn list_max(app: &App) -> f32 {
    app.content_max() + 2.0 * tk::LIST_PAD + styles::THUMB
}

/// The width of a row, and of its content inside `ROW_PAD`, in a list `width` wide. The list
/// keeps `LIST_PAD` on the left and `LIST_PAD` plus the scrollbar's lane (`styles::THUMB`) on the
/// right, and its rows stop at `most`.
pub(crate) fn row_width(width: f32, most: f32) -> (f32, f32) {
    let row_w = (width - 2.0 * tk::LIST_PAD - styles::THUMB).clamp(0.0, most);
    (row_w, (row_w - 2.0 * tk::ROW_PAD).max(0.0))
}

/// The results: only the rows on screen are built, whatever the number of matches. Each row
/// sits in slot `index % slots` and keeps that slot while it stays on screen (`List::slots`), so
/// scrolling lays out only the rows that come into view. The list keeps its own scroll position
/// (`list::List`) and draws its own scrollbar, in the 6px lane over the list's right padding,
/// so the rows keep their width whether it shows or not.
///
/// The answer or the command, the other reading's rows and the top hits are the start of what
/// scrolls: one scroll position for them and the rows (`List::set_above`), so that they never keep
/// room the person scrolls for, and the wheel or a finger over them does what it does anywhere else.
///
/// They come and go as the person types, so they always have their place, empty when there is
/// nothing: iced matches widgets to their state by place, and the list alone in one view and under
/// a block in the next had every row's text shaped again.
pub(crate) fn results(app: &App, width: f32) -> El<'_> {
    // The columns, laid out once for the header and all the rows.
    let (row_w, inner) = row_width(width, app.content_max());
    let look = Look::of(app, inner);
    let cells = look.cells().filter(|_| app.header_shows());
    // With no list to scroll with, they stand over what says so.
    let alone = (app.home() || no_list(app)).then(|| {
        column![
            or_empty(lead(app, row_w)),
            or_empty(other_block(app, &look, row_w, inner)),
            or_empty(top_hits(app, &look, row_w, inner).filter(|_| over_empty(app))),
        ]
        .into()
    });
    column![
        or_empty(cells.map(|cells| header(app, cells, width))),
        or_empty(alone),
        list_results(app, &look, width, row_w, inner),
    ]
    .into()
}

/// Whether the empty state stands in the list's place. (The list of a line that is no search is not
/// empty but unknown.)
fn no_list(app: &App) -> bool {
    app.list.is_empty() || app.no_search()
}

/// Whether apps or pages of the settings stand over the empty state: no file has their name.
pub(crate) fn over_empty(app: &App) -> bool {
    no_list(app) && !app.home() && !app.no_search() && !app.top_hits().is_empty()
}

/// The height of the line over the results that is no file (`app::lead`), with the room around it.
pub(crate) fn lead_height(app: &App) -> f32 {
    match app.leads() {
        true => tk::sizes().row_tall + 2.0 * tk::LIST_PAD,
        false => 0.0,
    }
}

/// The answer to the sum typed, which a click or Enter copies, or the command, which they run.
fn lead(app: &App, row_w: f32) -> Option<El<'_>> {
    use crate::app::lead::Lead;
    let t = app.tokens;
    let s = tk::sizes();
    let on = app.on_lead();
    let (mark, said, note, rolled) = match app.lead.as_ref()? {
        Lead::Answer(a) if a.rolled => (icons::die(t.spell), &a.shown, &a.note, true),
        Lead::Answer(a) => (icons::calculator(t.spell), &a.shown, &a.note, false),
        Lead::Run(command) => (
            icons::glyph(crate::Glyph::Terminal, t.spell),
            command,
            &None,
            false,
        ),
        Lead::NoAnswer(_) | Lead::NoCommand => return None,
    };
    let runs = app.command().is_some();
    let (hint, spoken) = match runs {
        true => ("Enter to run in a terminal", "Run in a terminal"),
        false => ("Enter to copy", "Answer"),
    };
    let again = rolled.then(|| {
        let words = row![label("Roll again", s.caption, t.spell)]
            .extend(key_hint(t, "Tab"))
            .spacing(tk::SPACE_SM)
            .align_y(Alignment::Center);
        quiet_at(t, words, false, Message::RollAgain, s.control)
    });
    let copy = on.then(|| label(hint, s.caption, t.ink_faint).into());
    let mut end = 0.0;
    if again.is_some() {
        end += sans_width("Roll again", s.caption) + kbd_width("Tab") + 4.0 * tk::SPACE_MD;
    }
    if on {
        end += sans_width(hint, s.caption) + tk::SPACE_LG;
    }
    // The answer goes before what else there is to say of it.
    let room = row_w - 2.0 * tk::ROW_PAD - s.icon - COL_GAP - end - tk::SPACE_LG;
    // (Semibold, it is a little wider than `sans_width` says.)
    let whole = data::shown(said);
    let shown = fit_text(&whole, room.max(0.0) / 1.08, s.query);
    let cut = (shown != whole).then_some(whole);
    let left = room - sans_width(&shown, s.query) * 1.08 - tk::SPACE_LG;
    let note = note.as_deref().filter(|_| left > 40.0);
    let note = fit_label(t, note.unwrap_or_default(), left, s.caption, t.ink_muted);
    let content = row![
        icon(mark, s.icon),
        whole_over(t, label(shown, s.query, t.ink).font(SANS_SEMIBOLD), cut),
        note,
        hfill(),
    ]
    .extend(again)
    .extend(copy)
    .spacing(COL_GAP)
    .align_y(Alignment::Center);
    let line = button(mid(content))
        .height(s.row_tall)
        .width(row_w)
        .padding([0.0, tk::ROW_PAD])
        .on_press(Message::UseLead)
        .flat_row(t, tk::RADIUS_MD, on);
    let line = with_mark(t, line, s.row_tall, on);
    let said = said.clone();
    let line = crate::a11y::selectable(line, on, move || format!("{spoken}: {said}"));
    let line = container(line).padding(tk::LIST_PAD);
    Some(line.height(lead_height(app)).into())
}

/// The height of a heading over rows ("Top hits").
pub(crate) fn heading_height() -> f32 {
    tk::SPACE_SM + tk::line(tk::sizes().caption) + tk::SPACE_XXS
}

/// The height of the heading over the other reading's rows, which has the button that shows all of
/// them: the key's cap beside its words, or the room a finger needs.
fn other_heading_height() -> f32 {
    let caption = tk::line(tk::sizes().caption);
    let button = if crate::system::touch() {
        caption + 2.0 * tk::SPACE_LG
    } else {
        caption.max(tk::KEY_CAP)
    };
    heading_height() - caption + button
}

/// The height of what stands over the rows and scrolls with them (`List::set_above`): the answer
/// or the command, the other reading's rows and the top hits, with their headings. From the sizes
/// they are made with, as the list places its rows before anything is laid out.
pub(crate) fn above_list(app: &App) -> f32 {
    let hits = app.top_hits();
    let top = hits.len().checked_sub(1).map_or(0.0, |last| {
        // "All matches" is under the last.
        top_hit_ends(app, last) + heading_height()
    });
    lead_height(app) + other_height(app) + top
}

/// The height of a row over the list.
fn above_row(app: &App, at: RowAt, item: &Item, selected: bool) -> f32 {
    let tall = crate::system::touch() || item.quote.is_some() || (selected && app.folder_dropped());
    match app.dragged_row() {
        Some((row, h)) if row == at => h,
        _ if tall => app.list.tall_height(),
        _ => app.list.row,
    }
}

/// The height of `other_block`.
fn other_height(app: &App) -> f32 {
    let other = app.readings.other.as_ref();
    let Some(o) = other.filter(|_| app.reading_heads().is_some()) else {
        return 0.0;
    };
    let rows = o.items.iter().enumerate();
    let rows = rows.map(|(k, item)| above_row(app, RowAt::Other(k), item, false));
    // A line parts the two readings.
    let line = 2.0 * tk::SPACE_XS + 1.0;
    tk::SPACE_XS + other_heading_height() + rows.sum::<f32>() + line + heading_height()
}

/// Where top hit `k` ends, from the top of the first heading over them: each kind has one over
/// its own.
fn top_hit_ends(app: &App, k: usize) -> f32 {
    let hits = &app.top_hits()[..=k];
    let headings = 1 + hits.windows(2).filter(|w| w[0].of != w[1].of).count();
    let row = |(k, top): (usize, &crate::TopItem)| {
        above_row(
            app,
            RowAt::Top(k),
            &top.item,
            app.top_at == Some(k) && !app.on_lead(),
        )
    };
    headings as f32 * heading_height() + hits.iter().enumerate().map(row).sum::<f32>()
}

/// Where top hit `k` starts and ends, from the top of all that scrolls. The first of them starts
/// there itself, and one right under a heading with it: the arrows bring those into view too.
pub(crate) fn top_hit_place(app: &App, k: usize) -> (f32, f32) {
    let over = lead_height(app) + other_height(app);
    let top = match k.checked_sub(1) {
        Some(before) => over + top_hit_ends(app, before),
        None => 0.0,
    };
    (top, over + top_hit_ends(app, k))
}

/// `el`, or nothing in its place. (A `Space` of a fixed height of 0 would not do: iced's
/// columns and rows leave such a child out.)
pub(crate) fn or_empty(el: Option<El<'_>>) -> El<'_> {
    el.unwrap_or_else(|| Space::new().into())
}

/// The reading of the query that is not in the list, when it found something: its first
/// rows, which open on a click, and a header over each part ("As Hebrew" over the block and
/// "As typed" over the list, or the other way round after Tab). Tab or "Show all" fills the
/// list with it.
fn other_block<'a>(app: &'a App, look: &Look, row_w: f32, inner: f32) -> Option<El<'a>> {
    let t = app.tokens;
    let o = app.readings.other.as_ref()?;
    let [(beside, beside_text), (listed, listed_text)] = app.reading_heads()?;
    let head = |left: El<'static>, right: El<'static>, height: f32| -> El<'static> {
        container(
            row![left, hfill(), right]
                .spacing(tk::SPACE_LG)
                .align_y(Alignment::Center),
        )
        .width(row_w)
        .height(height)
        .padding(Padding {
            top: tk::SPACE_SM,
            bottom: tk::SPACE_XXS,
            left: tk::ROW_PAD,
            right: tk::ROW_PAD,
        })
        .into()
    };
    let titled = |words: String, text: String| -> El<'static> {
        row![
            label(words, tk::sizes().caption, t.ink_muted),
            label(text, tk::sizes().caption, t.ink).font(SANS_SEMIBOLD),
        ]
        .spacing(tk::SPACE_SM)
        .into()
    };
    let more = button(
        row![label(
            format!("Show all {}", o.count.map(group).unwrap_or_default()),
            tk::sizes().caption,
            t.spell
        )]
        .extend(key_hint(t, "Tab"))
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center),
    )
    .padding(if crate::system::touch() {
        [tk::SPACE_LG, tk::SPACE_XS]
    } else {
        [0.0, 0.0]
    })
    .on_press(Message::SwapReading)
    .style(styles::bare);
    let mut c = column![head(
        titled(beside, data::shown(&beside_text).into_owned()),
        more.into(),
        other_heading_height(),
    )]
    .padding(Padding {
        left: tk::LIST_PAD,
        top: tk::SPACE_XS,
        ..Padding::ZERO
    });
    for (k, item) in o.items.iter().enumerate() {
        let at = RowAt::Other(k);
        let height = look.height_at(at, item, false);
        let open = Message::OpenOther(item.row.path.clone());
        let row = row_button(t, item, at, false, inner, look, height, open);
        let look = look.clone();
        let row = crate::a11y::selectable(row, false, move || spoken(item, &look, height));
        c = c.push(container(row).width(row_w));
    }
    c = c.push(
        container(hline(t.divider, 1.0))
            .width(row_w)
            .padding([tk::SPACE_XS, 0.0]),
    );
    c = c.push(head(
        titled(listed, data::shown(&listed_text).into_owned()),
        label(
            match (app.readings.main_count, app.run.count_bound) {
                (None, Some(b)) => format!("at most {}", group(b)),
                _ => app.shown_main_count.map(group).unwrap_or_default(),
            },
            tk::sizes().caption,
            t.ink_muted,
        )
        .into(),
        heading_height(),
    ));
    Some(c.into())
}

/// "1 result", "2,048 results".
pub(crate) fn results_word(n: u64) -> String {
    counted(n, "result")
}

/// The list of results, or the first view or the empty state in its place.
fn list_results<'a>(app: &'a App, look: &Look, width: f32, row_w: f32, inner: f32) -> El<'a> {
    let t = app.tokens;
    if app.home() {
        return home(app, width);
    }
    if no_list(app) {
        return container(empty_state(app))
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    }
    let l = &app.list;
    let (a, b) = l.shown();
    let mut slots: Vec<Option<(El, f32)>> = (0..l.slots()).map(|_| None).collect();
    for i in a..b {
        let in_list = app.top_at.is_none() && !app.on_lead();
        let selected = i == l.selected && in_list && app.shows_selection();
        let el = match l.slot(i) {
            list::Slot::Item(item) => {
                let open = l.open_at() == Some(i);
                let t = match app.is_going(&item.row.path) {
                    true => t.faded(GOING),
                    false => t,
                };
                result_row_with(t, item, i, selected, inner, look, l.row_height(i), open)
            }
            list::Slot::Header => {
                // Its arrow turns as the section opens or closes.
                let c = &app.motion.chevron;
                let turn = if c.moving(app.now) {
                    c.at(app.now)
                } else if l.section_open() {
                    1.0
                } else {
                    0.0
                };
                similar_header(t, l, i, selected, look.lead, inner, turn)
            }
            list::Slot::Inside => inside_header(t, l, i, selected, look.lead),
            list::Slot::Offer => inside_offer(app, i, selected, look.lead),
            // Not fetched yet: room for it, which fills in when it comes.
            list::Slot::Missing => Space::new().height(l.row_height(i)).into(),
        };
        // A line about the results is as high as the rows, and has their bar while it is selected
        // and their edge to drag.
        let el = match l.slot(i) {
            list::Slot::Inside | list::Slot::Header | list::Slot::Offer => {
                let high = l.row_height(i);
                with_edge(
                    t,
                    with_mark(t, el, high, selected),
                    RowAt::List(i),
                    high,
                    look,
                )
            }
            _ => el,
        };
        let at = i % slots.len();
        slots[at] = Some((el, (l.top(i) - l.scroll) as f32));
    }
    // Before the rows, as it is read. Not made while it is scrolled out of view, like any row.
    let above = l.above_shows().then(|| {
        column![
            or_empty(lead(app, row_w)),
            or_empty(other_block(app, look, row_w, inner)),
            or_empty(top_hits(app, look, row_w, inner)),
        ]
        .into()
    });
    let mut placed = Slots::new().push(or_empty(above), Point::new(0.0, -l.scroll as f32), width);
    for slot in slots {
        placed = match slot {
            Some((el, y)) => placed.push(el, Point::new(tk::LIST_PAD, y), row_w),
            None => placed.push(Space::new(), Point::ORIGIN, 0.0),
        };
    }
    let rows = container(placed)
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true);
    // A drag of the thumb follows the pointer anywhere in the window (the shell listens
    // while one is on), so the list itself only scrolls.
    let area = mouse_area(rows).on_scroll(Message::Wheel);
    // A finger drags it, and a flick glides on (a touchpad's pixels, as far as it knows).
    let more = [l.scroll > 0.0, l.scroll < l.max_scroll()];
    let area = crate::touch::drag_scroll(
        area,
        |dy| Message::Wheel(iced::mouse::ScrollDelta::Pixels { x: 0.0, y: dy }),
        more,
    );
    let area = crate::a11y::list(area, "Results");
    // Its height, before a frame where the window took it to be another.
    let area = crate::quiet::height_check(area, app.list.height, Message::ListSize);
    // Always two layers, so the rows keep their state when the scrollbar comes or goes.
    let bar = or_empty(scrollbar(app));
    stack![area, bar].into()
}

/// The header of the similar section, row `i` of the list: entries that match the words only
/// loosely (`rprt` or `reprot` for `report`, folder words likewise). A click or Enter opens or
/// closes it. Its arrow stands in the place of the rows' icons, `lead` wide, of `inner` in all.
fn similar_header<'a>(
    t: Tokens,
    l: &list::List,
    i: usize,
    selected: bool,
    lead: f32,
    inner: f32,
    turn: f32,
) -> El<'a> {
    let open = l.section_open();
    let n = l.similar.len();
    let count = if n >= engine::SIMILAR_ROWS {
        format!("{n}+")
    } else {
        n.to_string()
    };
    // The arrow pointing right gives way to the one pointing down as the section opens
    // (`turn` 0 to 1), in ten steps so that few arrow pictures are made. (A turned picture
    // would be nicer, but the software renderer does not draw one.)
    let step = (turn.clamp(0.0, 1.0) * 10.0).round() / 10.0;
    let ink = |a: f32| Color {
        a: t.ink_muted.a * a,
        ..t.ink_muted
    };
    let mark = if crate::system::touch() {
        tk::SPACE_LG
    } else {
        MARK
    };
    let chevron: El = if step <= 0.0 {
        icon(icons::chevron_right(t.ink_muted), mark)
    } else if step >= 1.0 {
        icon(icons::chevron(t.ink_muted), mark)
    } else {
        stack![
            icon(icons::chevron_right(ink(1.0 - step)), mark),
            icon(icons::chevron(ink(step)), mark),
        ]
        .into()
    };
    // The key hint shows only where it would work: a tap anywhere on a touch screen, Enter
    // on the selected header.
    let hint = match (open, selected) {
        (true, _) => "Letters in order, not side by side",
        (false, _) if crate::system::touch() => "Tap to show",
        (false, true) => "Enter to show",
        (false, false) => "",
    };
    let what = if n == 1 {
        "close match"
    } else {
        "close matches"
    };
    let (said, size) = (format!("{count} {what}"), tk::sizes().caption);
    // Left out, rather than cut, where a phone or large text leaves it no room.
    let room = inner - lead - 3.0 * COL_GAP - sans_width(&said, size);
    let hint = if sans_width(hint, size) <= room {
        hint
    } else {
        ""
    };
    let content = row![
        container(chevron).width(lead).align_x(Alignment::Center),
        label(said, size, t.ink_muted),
        hfill(),
        label(hint, tk::sizes().caption, t.ink_faint),
    ]
    .spacing(COL_GAP)
    .align_y(Alignment::Center);
    button(mid(content))
        .height(l.row_height(i))
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press(Message::Click(i))
        .flat_row(t, tk::RADIUS_MD, selected)
}

/// The header of the files known to hold the words, row `i` of the list. Where there are more
/// than it shows, a click or Enter shows them.
fn inside_header<'a>(t: Tokens, l: &list::List, i: usize, selected: bool, lead: f32) -> El<'a> {
    let (total, most) = (l.inside_total(), list::INSIDE_MOST);
    let n = |n: usize| group(n as u64);
    let more = match (l.inside_opens(), l.inside_open()) {
        (false, _) => String::new(),
        (_, true) => "Show fewer".into(),
        _ if total > most => format!("Show {} of {}", n(most), n(total)),
        _ => format!("Show all {}", n(total)),
    };
    let content = row![
        container(icon(icons::look_inside(t.ink_muted), tk::sizes().icon))
            .width(lead)
            .align_x(Alignment::Center),
        label("Inside files", tk::sizes().caption, t.ink_muted),
        hfill(),
        label(more, tk::sizes().caption, t.spell),
    ]
    .spacing(COL_GAP)
    .align_y(Alignment::Center);
    button(mid(content))
        .height(l.row_height(i))
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press_maybe(l.inside_opens().then_some(Message::Click(i)))
        .flat_row(t, tk::RADIUS_MD, selected)
}

/// "Search inside 24,692 files": the button of the empty state, and the last line of a list.
/// "More" files where an index told of some.
pub(crate) fn inside_words(app: &App) -> String {
    let files = app.files_inside().unwrap_or_default();
    match app.look_inside.as_ref().is_some_and(|l| l.known > 0) {
        true => format!("Search inside {}", counted(files, "more file")),
        false => format!("Search inside {}", counted(files, "file")),
    }
}

/// The last line of the list, row `i`: look for the words inside files.
fn inside_offer(app: &App, i: usize, selected: bool, lead: f32) -> El<'_> {
    let t = app.tokens;
    let words = inside_words(app);
    let hint = (selected && !crate::system::touch()).then_some("Enter to search");
    let content = row![
        container(icon(icons::look_inside(t.spell), tk::sizes().icon))
            .width(lead)
            .align_x(Alignment::Center),
        label(words, tk::sizes().caption, t.spell),
        hfill(),
        label(hint.unwrap_or_default(), tk::sizes().caption, t.ink_faint),
    ]
    .spacing(COL_GAP)
    .align_y(Alignment::Center);
    button(mid(content))
        .height(app.list.row_height(i))
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press(Message::Click(i))
        .flat_row(t, tk::RADIUS_MD, selected)
}

/// The top hits over the results: what the history ranks first for the words typed. They
/// are rows of the results too, so the count below stays the count of matches.
fn top_hits<'a>(app: &'a App, look: &Look, row_w: f32, inner: f32) -> Option<El<'a>> {
    let hits = app.top_hits();
    if hits.is_empty() {
        return None;
    }
    let t = app.tokens;
    let heading = |s: &'static str| -> El<'static> {
        container(label(s, tk::sizes().caption, t.ink_faint))
            .height(heading_height())
            .padding(Padding {
                top: tk::SPACE_SM,
                bottom: tk::SPACE_XXS,
                left: tk::LIST_PAD + tk::ROW_PAD,
                right: tk::ROW_PAD,
            })
            .into()
    };
    let mut c = column![];
    for (k, top) in hits.iter().enumerate() {
        // Each kind is under a heading of its own (`appcore::search::top_rows` has their order).
        if k == 0 || top.of != hits[k - 1].of {
            c = c.push(heading(match top.of {
                Top::App => "Apps",
                Top::Page => "System settings",
                Top::Hit => "Top hits",
            }));
        }
        let selected = app.top_at == Some(k) && !app.on_lead() && app.shows_selection();
        let (at, item) = (RowAt::Top(k), &top.item);
        let height = look.height_at(at, item, selected);
        let click = Message::TopClick(k);
        let row = row_button(t, item, at, selected, inner, look, height, click);
        let look = look.clone();
        let row = crate::a11y::selectable(row, selected, move || spoken(&top.item, &look, height));
        let row = mouse_area(row).on_right_press(Message::TopMenu(k));
        c = c.push(container(container(row).width(row_w)).padding(Padding {
            left: tk::LIST_PAD,
            ..Padding::ZERO
        }));
    }
    if !no_list(app) {
        c = c.push(heading("All matches"));
    }
    Some(c.into())
}

/// The scrollbar's lane at the list's right edge, and its thumb, when the list is taller than
/// the view. A press on the thumb grabs it; elsewhere in the lane, the thumb jumps there.
fn scrollbar(app: &App) -> Option<El<'_>> {
    let t = app.tokens;
    let (top, len) = app.list.thumb()?;
    // Under the pointer or held, the thumb widens and darkens, so it reads as something to
    // grab.
    let active = app.list.drag.is_some() || app.list.bar_over;
    let w = if active { THUMB_WIDE } else { styles::THUMB };
    let thumb = container(Space::new().width(w).height(len)).style(styles::thumb(t, active));
    let lane = column![Space::new().height(top), thumb]
        .width(BAR_LANE)
        .height(Length::Fill)
        .align_x(Alignment::End);
    // Where a press lands comes with the press, so pointer moves over the lane are no
    // messages. The lane ends the drag it starts, wherever the button comes up (the shell's
    // subscription also does, should the lane be gone by then).
    let lane = mouse_area(lane)
        .on_enter(Message::BarOver(true))
        .on_exit(Message::BarOver(false));
    let lane = crate::pressed_at::pressed_at(lane, |p| Message::BarPress(p.y))
        .on_release(Message::BarRelease);
    Some(
        container(lane)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::End)
            .into(),
    )
}

/// How much of its ink a row keeps whose entry is on its way to the bin.
const GOING: f32 = 0.4;
/// The list's thumb under the pointer or held; the lane that catches the pointer around it.
const THUMB_WIDE: f32 = 8.0;
const BAR_LANE: f32 = 10.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use crate::Order;
    use appcore::columns::Table;
    use iced::advanced::layout::Limits;
    use iced::advanced::widget::Tree;
    use iced::Size;

    /// The summon window is as high as what it shows: its list has all its rows' height and no
    /// hole under them, whatever stands over it.
    #[test]
    fn the_summoned_window_fits_its_results() {
        let found = |n: usize| -> Vec<Item> {
            let name = |i| format!("report-{i}.txt");
            (0..n).map(|i| item(&name(i), "/home", "report")).collect()
        };
        let hit = |of: Top, k: usize| crate::TopItem {
            item: item(&format!("report-top-{k}.txt"), "/home", "report"),
            why: engine::Why::default(),
            of,
        };
        let nothing = |_: &mut App| {};
        // No room for the folder, which then stands under the selected name.
        let no_folder = |app: &mut App| app.width = 500.0;
        let slow = |folder: Option<&str>| appcore::inside::Slow {
            files: 12_345,
            took: std::time::Duration::from_secs(7),
            folder: folder.map(Into::into),
        };
        let banner = |app: &mut App| app.run.slow = Some(slow(None));
        let long_banner = |app: &mut App| {
            app.run.slow = Some(slow(Some("/home/ada/The studio's plans and invoices")));
        };
        let answer = |app: &mut App| {
            let four = appcore::sums::forced("2+2").unwrap();
            app.lead = Some(crate::app::lead::Lead::Answer(four));
        };
        // Each: the rows, the close matches (one more line), the top hits, whether the header
        // shows, the other keyboard layout's rows, and what else is so.
        type Case<'a> = (
            usize,
            usize,
            Vec<crate::TopItem>,
            bool,
            usize,
            &'a dyn Fn(&mut App),
        );
        let cases: [Case; 13] = [
            (4, 0, vec![], true, 0, &nothing),
            (3, 2, vec![], true, 0, &nothing),
            (6, 0, vec![], false, 0, &nothing),
            (3, 0, vec![hit(Top::Hit, 0)], true, 0, &nothing),
            (
                3,
                0,
                vec![hit(Top::App, 0), hit(Top::Hit, 1)],
                true,
                0,
                &nothing,
            ),
            (
                3,
                0,
                vec![hit(Top::App, 0), hit(Top::Page, 1), hit(Top::Hit, 2)],
                true,
                0,
                &nothing,
            ),
            (3, 0, vec![], true, 2, &nothing),
            (4, 0, vec![], true, 0, &no_folder),
            (3, 0, vec![hit(Top::Hit, 0)], true, 0, &no_folder),
            (4, 0, vec![], true, 0, &banner),
            (4, 0, vec![], true, 0, &long_banner),
            (3, 0, vec![], true, 0, &answer),
            (2, 0, vec![hit(Top::Hit, 0)], true, 0, &answer),
        ];
        for (i, (n, close, top, header, other, more)) in cases.into_iter().enumerate() {
            let case = format!(
                "{i}: {n} rows, {close}, {} hits, {header}, {other}",
                top.len()
            );
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            app.summon = true;
            app.width = crate::shell::SUMMON.width;
            app.line.text = "report".into();
            app.table.summon.header = header;
            app.list.put(0, found(n), n + 1);
            app.list.set_similar(found(close));
            app.top = top;
            if other > 0 {
                app.readings.other = Some(other_reading(found(other)));
            }
            app.top_at = (!app.top.is_empty()).then_some(0);
            more(&mut app);
            app.fit_list();
            let high = app.summon_height();
            assert!((240.0..460.0).contains(&high), "{case}: {high}");
            let mut el = view(&app);
            let mut tree = Tree::new(el.as_widget());
            let limits = Limits::new(Size::ZERO, Size::new(app.width, high));
            let node = el.as_widget_mut().layout(&mut tree, &renderer(), &limits);
            let list = list_height(&node, app.list.slots()).expect("the list");
            let rows = app.list.content_height() as f32;
            // Each heading is counted as whole pixels, so there may be one or two more.
            let over = list - rows;
            assert!((-0.5..=2.0).contains(&over), "{case}: {list} for {rows}");
        }
    }

    /// The height of the node holding the list's `slots` places for rows.
    fn list_height(node: &iced::advanced::layout::Node, slots: usize) -> Option<f32> {
        if node.children().len() == 1 + slots {
            return Some(node.size().height);
        }
        let mut children = node.children().iter();
        children.find_map(|child| list_height(child, slots))
    }

    /// cosmic-text 0.15 panics on a line holding two paragraphs of different direction
    /// (`ShapeLine::build` asserts they match). U+2029 between Latin and Hebrew is such a
    /// line, and a file may be named that way.
    #[test]
    fn a_paragraph_separator_between_directions_never_reaches_the_shaper() {
        use iced::advanced::graphics::text::cosmic_text as ct;
        use std::panic::{catch_unwind, AssertUnwindSafe};
        let raw = "notes\u{2029}דוח.txt";

        // The mechanism, on a font system of its own (a panic under the window's shared one
        // would poison it for every other test).
        let mut db = ct::fontdb::Database::new();
        db.load_font_data(include_bytes!("../../fonts/IBMPlexSans-Regular.ttf").to_vec());
        let mut fonts = ct::FontSystem::new_with_locale_and_db("en".into(), db);
        let attrs = ct::AttrsList::new(&ct::Attrs::new().family(ct::Family::Name("IBM Plex Sans")));
        // The panic's message, if shaping `s` panics.
        let mut shape = |s: &str| -> Option<String> {
            let hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(|_| {}));
            let out = catch_unwind(AssertUnwindSafe(|| {
                ct::ShapeLine::new(&mut fonts, s, &attrs, ct::Shaping::Advanced, 8);
            }));
            std::panic::set_hook(hook);
            out.err().map(|e| {
                e.downcast_ref::<String>()
                    .cloned()
                    .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default()
            })
        };
        for bad in [raw, "a\u{1e}א", "a\u{85}א", "שלום\u{2029}hello"] {
            let why = shape(bad);
            assert!(
                why.as_deref().is_some_and(|m| m.contains("left == right")),
                "{bad:?} no longer trips the direction assert ({why:?}): is this still needed?"
            );
            for fixed in [data::shown(bad), data::shown_lines(bad), data::typed(bad)] {
                assert_eq!(shape(&fixed), None, "{fixed:?}");
            }
        }

        // And through the window: a result row, the preview pane with its heading, folders
        // and a previewed line, the footer's notice, and the query field.
        let folder = "/home/ada/\u{5d0}\u{2029}b/x";
        let it = item(raw, folder, "notes");
        let t = tk::LIGHT;
        for selected in [false, true] {
            let inner = inner_for(1000.0);
            lay(result_row(t, &it, 0, selected, inner, false), inner + 20.0);
        }
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 1300.0;
        app.preview = Some(true);
        app.line.text = raw.into();
        app.notice = Some(format!("Saved as @{raw}"));
        let ask = crate::preview::Ask::new(it.row.path.clone(), 1, 0, false);
        let tricky = "abc\u{1e}דוח\u{2029}def";
        app.list.put(0, vec![it], 2);
        // As plain lines and as highlighted code.
        for body in [
            Body::Lines(std::sync::Arc::new(crate::preview::Lines {
                total: 3,
                start: 0,
                lines: vec![
                    crate::textfile::plain_line("first"),
                    crate::textfile::plain_line(tricky),
                    vec![crate::preview::Run {
                        text: data::shown(tricky).into_owned(),
                        color: Some(Color::from_rgb(0.8, 0.2, 0.2)),
                    }],
                ],
                widest: 20,
                capped: true,
                grey: false,
                hex: false,
            })),
            Body::Note("password protected".into()),
            sheet_body(tricky),
        ] {
            app.shown = Some(std::sync::Arc::new(Preview::of(ask.clone(), body)));
            lay(view(&app), 1300.0);
        }
    }

    /// The rows keep their state, and with it their laid-out text, whatever comes and goes
    /// over them and beside them: the top hits, the other reading's rows, the preview pane.
    #[test]
    fn the_rows_keep_their_state_whatever_stands_around_them() {
        for width in [1300.0, 800.0] {
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            (app.width, app.height) = (width, 700.0);
            app.preview = Some(false);
            app.line.text = "q".into();
            app.list.height = 500.0;
            let rows = (0..8).map(|i| item(&format!("q{i}.txt"), "/home/ada", "q"));
            app.list.put(0, rows.collect(), 8);
            // The rows alone, for what comes over them; the whole window, for the pane.
            let mut list = Tree::new(results(&app, width).as_widget());
            let mut whole = Tree::new(view(&app).as_widget());
            let before = [states(&list), states(&whole)];
            assert!(before[0].len() > 8 * 3 && before[1].len() > before[0].len());

            let mut see = |app: &mut App, what: &str| {
                app.fit_list();
                list.diff(results(app, width).as_widget());
                assert_eq!(lost(&before[0], &list), 0, "{width}: {what}");
            };
            app.top = vec![crate::TopItem {
                item: item("quay.pdf", "/home/ada", "q"),
                why: Default::default(),
                of: Top::Hit,
            }];
            see(&mut app, "top hits came");
            app.top.clear();
            see(&mut app, "top hits went");
            app.readings.other = Some(other_reading(vec![item("a.pdf", "/home/ada", "")]));
            assert!(app.reading_heads().is_some());
            see(&mut app, "the other reading came");
            app.readings.other = None;
            see(&mut app, "the other reading went");
            // (Where the pane lies over the list, it leaves room for fewer columns.)
            for on in [true, false].into_iter().filter(|_| width > tk::NARROW) {
                app.preview = Some(on);
                whole.diff(view(&app).as_widget());
                assert_eq!(lost(&before[1], &whole), 0, "{width}: the pane shows: {on}");
            }
        }
    }

    /// The rows keep their state when the header or a column comes, and as they get higher.
    #[test]
    fn the_rows_keep_their_state_as_the_table_changes() {
        let mut app = table_window(Table::default(), 1300.0);
        app.table.full.header = false;
        let mut tree = Tree::new(results(&app, 1300.0).as_widget());
        let before = states(&tree);
        assert!(before.len() > 5 * 4);
        let mut see = |app: &App, what: &str| {
            tree.diff(results(app, 1300.0).as_widget());
            assert_eq!(lost(&before, &tree), 0, "{what}");
        };
        app.table.full.header = true;
        see(&app, "the header came");
        app.table.columns.extend([Column::Type, Column::Marks]);
        see(&app, "columns came");
        app.order = Order::by(Column::Marks);
        see(&app, "ordered by another");
        app.list.set_row(60.0);
        see(&app, "higher rows");
        app.table.full.header = false;
        see(&app, "the header went");
    }

    /// Whatever height the person gave the rows, or gives one while its edge is dragged, each is
    /// drawn where the list places it and as high as its place, and a top hit as high as the
    /// rows under it.
    #[test]
    fn rows_fill_the_places_the_list_gives_them() {
        for (width, quote) in [
            (1000.0, None),
            (700.0, None),
            (700.0, Some("a line of text")),
        ] {
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            app.line.text = "notes".into();
            app.width = width;
            app.list.height = 300.0;
            app.list.quotes = quote.is_some();
            let made = |i: usize| Item {
                quote: quote.map(String::from),
                ..item(&format!("notes-{i}.txt"), "/home/ada", "notes")
            };
            app.list.put(0, (0..40).map(made).collect(), list::PAGE);
            app.top = vec![crate::TopItem {
                item: item("notes.txt", "/home/ada", "notes"),
                why: Default::default(),
                of: Top::Hit,
            }];
            let heights = [24.0, 28.0, 44.0, 56.0];
            let drags = [None, Some((7, 36.0)), Some((6, 60.0)), Some((9, 24.0))];
            for (h, drag) in heights.into_iter().flat_map(|h| drags.map(|d| (h, d))) {
                app.list.select(7);
                app.fit_list();
                app.list.set_row(h);
                app.list.drag_row(drag);
                app.list.reveal();
                let l = &app.list;
                let node = lay(results(&app, width), width);
                let slots = slots(&node).expect("the row slots");
                let (a, b) = l.shown();
                for (i, slot) in slots.iter().enumerate().take(b).skip(a) {
                    let row = slot.bounds();
                    let place = ((l.top(i) - l.scroll) as f32, l.row_height(i));
                    let made = format!("row {i} at {h}, {drag:?}, {width} wide");
                    assert_eq!((row.y, row.height), place, "{made}");
                }
                let (row_w, inner) = row_width(width, app.content_max());
                let look = Look::of(&app, inner);
                let top = lay(top_hits(&app, &look, row_w, inner).unwrap(), width);
                assert_eq!(top.children()[1].size().height, h, "the top hit");
            }
        }
    }

    /// Results with an answer over them, top hits, an app among them, and the other reading's rows.
    fn stacked(mut app: App) -> App {
        let answer = appcore::sums::clear("2+2").expect("an answer");
        app.lead = Some(crate::app::lead::Lead::Answer(answer));
        app.lead_left = true;
        app.readings.other = Some(other_reading(vec![item("a.pdf", "/home/ada", ""); 2]));
        assert!(app.reading_heads().is_some());
        let hit = |k: usize| crate::TopItem {
            item: item(&format!("notes-top-{k}.txt"), "/home/ada", "notes"),
            why: Default::default(),
            of: if k == 0 { Top::App } else { Top::Hit },
        };
        app.top = (0..3).map(hit).collect();
        app.fit_list();
        app
    }

    /// The list places its rows under what stands over them before anything is laid out, so the
    /// height it is told must be the one it gets: on a phone, a tablet and a computer, at any size
    /// of text, with a taller selected one, and while one is dragged higher.
    #[test]
    fn what_stands_over_the_rows_is_as_high_as_the_list_is_told() {
        let check = |app: &App, what: &str| {
            let node = lay(results(app, app.width), app.width);
            let above = found(&node, app.list.slots()).expect("the list");
            assert_eq!(above.size().height, above_list(app), "{what}");
            assert_eq!(f64::from(above_list(app)), app.list.above(), "{what}");
            let last = app.top_hits().len() - 1;
            assert_eq!(
                top_hit_place(app, last).1 + heading_height(),
                above_list(app)
            );
        };
        fn found(
            node: &iced::advanced::layout::Node,
            slots: usize,
        ) -> Option<&iced::advanced::layout::Node> {
            if node.children().len() == 1 + slots {
                return node.children().first();
            }
            node.children().iter().find_map(|n| found(n, slots))
        }
        for width in [1100.0, 500.0] {
            let mut app = stacked(table_window(Table::default(), width));
            check(&app, "a mouse");
            app.set_top_at(Some(1));
            app.fit_list();
            check(&app, "one selected");
            let from = app.list.row;
            for at in [RowAt::Top(2), RowAt::Other(1)] {
                let _ = app.update(Message::TableGrab(Grip::Row(at, from), Point::ORIGIN));
                let _ = app.update(Message::TableDrag(Vector::new(0.0, 28.0)));
                assert_eq!(app.dragged_row(), Some((at, from + 28.0)));
                check(&app, "one dragged");
                app.give_up_drag();
                app.fit_list();
            }
        }
        for (width, text) in [(411.0, 1.0), (411.0, 1.7), (1000.0, 1.3)] {
            let app = stacked(touch_window(
                Table::default(),
                Size::new(width, 800.0),
                text,
            ));
            check(&app, &format!("a finger, {width} wide, text {text}"));
        }
        crate::system::set_touch_for_test(false);
        crate::system::set_text_scale_for_test(1.0);
    }

    /// The wheel or a finger over the top hits scrolls them away with the rows; they are not built
    /// any more once they are out of view.
    #[test]
    fn a_scroll_over_the_top_hits_takes_them_away() {
        let size = Size::new(411.0, 800.0);
        let mut app = stacked(touch_window(Table::default(), size, 1.0));
        app.list.set_total(200);
        let over = Point::new(200.0, results_top(&app) + 60.0);
        let wheel = iced::mouse::Event::WheelScrolled {
            delta: iced::mouse::ScrollDelta::Pixels { x: 0.0, y: -40.0 },
        };
        let sent = pointed(view(&app), size, &[(wheel, over)]);
        assert!(matches!(sent[..], [Message::Wheel(_)]), "{sent:?}");
        let mut live = Live::new(app);
        let mut sent = live.drag(over.x, &[0.0, -20.0, -40.0, -60.0].map(|y| over.y + y));
        sent.extend(live.lift());
        let taps = |m: &Message| matches!(m, Message::TopClick(_) | Message::OpenOther(_));
        assert!(!sent.iter().any(taps), "{sent:?}");
        let mut app = live.app;
        assert!(app.list.scroll > 20.0, "{}", app.list.scroll);
        app.list.scroll = 0.0;

        let top = |app: &App| {
            let shown = placed(app, size).into_iter();
            shown
                .filter(|(s, _)| s == "Top hits")
                .map(|(_, at)| at.y)
                .next()
        };
        let was = top(&app).expect("a heading");
        app.list.scroll_by(30.0);
        assert_eq!(top(&app), Some(was - 30.0));
        app.list.scroll_by(app.list.above());
        assert_eq!(top(&app), None);
        assert!(app.on_screen().all(|item| !item.name.contains("top")));
        crate::system::set_touch_for_test(false);
    }

    /// The arrows bring the hit they reach into view, the first with all that stands over it.
    #[test]
    fn the_arrows_bring_a_top_hit_back_into_view() {
        let mut app = stacked(table_window(Table::default(), 1100.0));
        app.list.height = 150.0;
        app.list.set_total(5);
        let _ = app.update(Message::Move(i64::MAX));
        assert!(!app.list.above_shows());
        let _ = app.update(Message::Move(-5));
        assert_eq!(app.top_at, Some(2));
        let (top, bottom) = top_hit_place(&app, 2);
        assert_eq!(app.list.scroll, f64::from(top));
        assert!(app.list.scroll + 150.0 >= f64::from(bottom));
        let _ = app.update(Message::Move(-2));
        assert_eq!(app.top_at, Some(0));
        // In so low a window the hit itself, with as much over it as fits.
        let (_, bottom) = top_hit_place(&app, 0);
        assert_eq!(app.list.scroll, f64::from(bottom) - 150.0);
        // In a higher one, all of it.
        app.list.height = 240.0;
        let _ = app.update(Message::Move(3));
        app.list.scroll_by(1e9);
        let _ = app.update(Message::Move(-3));
        assert_eq!((app.top_at, app.list.scroll), (Some(0), 0.0));
        // And the answer over them all, where the arrows end.
        app.list.scroll_by(1e9);
        let _ = app.update(Message::Move(-1));
        assert!(app.on_lead() && app.list.scroll == 0.0);
    }

    /// A phone on its side with the keyboard up (about 135 dp tall) leaves out the bottom bar
    /// and the line above the query, and its one-line rows let at least two show.
    #[test]
    fn a_short_window_keeps_two_rows() {
        crate::system::set_touch_for_test(true);
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 900.0;
        app.height = 135.0;
        assert!(app.short());
        assert_eq!(crate::bar::height(&app), 0.0);
        let rows = app.height - query_height(&app) - 1.0 - tk::LIST_PAD;
        assert!(
            rows >= 2.0 * short_row(),
            "{rows} for rows of {}",
            short_row()
        );
        assert_eq!(app.touch_row(), short_row());
        let it = item("report.pdf", "/home/ada", "rep");
        let node = lay(
            result_row(tk::LIGHT, &it, 0, true, inner_for(900.0), true),
            900.0,
        );
        assert_eq!(node.size().height, short_row());
        // Upright, with the keyboard up, it is not short.
        app.width = 411.0;
        app.height = 520.0;
        assert!(!app.short());
        crate::system::set_touch_for_test(false);
    }

    /// What one frame of the window costs on the CPU as the list grows: building the view,
    /// diffing and laying it out against the last frame's tree (text is shaped here), and
    /// drawing it. Run: `cargo test --profile gate -p dizzy-ui --lib -- --ignored
    /// --nocapture frame_cost`.
    #[test]
    #[ignore]
    fn frame_cost() {
        use iced::advanced::renderer::Style;
        use iced::advanced::Layout;
        use iced::{mouse, Rectangle};
        use std::time::Instant;
        let width = 1280.0;
        let height = 800.0;
        let mut r = renderer();
        let names: [(&str, &str); 4] = [
            ("plain", "notes-{i}-final-report.txt"),
            ("long", "QUARTERLY-BOARD-MEETING-MINUTES-APPROVED-BY-THE-AUDIT-COMMITTEE-{i}-WITH-ALL-SIGNATURES-AND-STAMPS-AND-A-VERY-LONG-TAIL-THAT-GOES-ON-AND-ON-AND-ON-final.docx"),
            ("hebrew", "דוח-רבעוני-של-ועדת-הביקורת-{i}-סופי-final.pdf"),
            ("cjk", "四半期取締役会議事録監査委員会承認済み署名入り{i}最終版final.txt"),
        ];
        // FRAME_COST="cjk 200" runs one case. FRAME_COST_RESIZE=1 narrows the window by 7px
        // each frame, as a live resize does, with the preview pane on. FRAME_COST_TABLE=all shows
        // every column in a wider window, and =drag drags the line after Name by 3px each frame.
        let only = std::env::var("FRAME_COST").ok();
        let resize = std::env::var_os("FRAME_COST_RESIZE").is_some();
        let table = std::env::var("FRAME_COST_TABLE").ok();
        let drag = table.as_deref() == Some("drag");
        let width = if table.is_some() { 1920.0 } else { width };
        for (label, pat) in names {
            for n in [200usize, 20_000, 1_000_000, 10_000_000] {
                if only.as_ref().is_some_and(|o| *o != format!("{label} {n}")) {
                    continue;
                }
                let t0 = Instant::now();
                let items: Vec<Item> = (0..n.min(1024))
                    .map(|i| {
                        full_item(
                            &pat.replace("{i}", &i.to_string()),
                            "/home/ada/Documents/projects/very/deep/folder/structure/that/keeps/going/board",
                            "final",
                        )
                    })
                    .collect();
                let make = t0.elapsed();
                let mut app = App::blank(engine::Engine::new(Vec::new()));
                app.first.saved.clear();
                app.first.suggested.clear();
                app.width = width;
                app.preview = Some(resize);
                app.line.text = "final".into();
                app.list.height = height - 120.0;
                app.list.set_total(n);
                // Half way down, as after a scroll.
                let at = (n / 2) / list::PAGE * list::PAGE;
                app.list.put(at, items, 1024);
                app.list.scroll = app.list.top(at);
                if table.is_some() {
                    app.kept = every_attribute();
                    app.table.columns = Column::ALL.to_vec();
                    assert_eq!(app.table_now().cells.len(), Column::ALL.len());
                }
                if drag {
                    let _ = app.update(Message::TableGrab(Grip::Divider(0), iced::Point::ORIGIN));
                }
                let mut tree: Option<Tree> = None;
                let mut frames = Vec::new();
                for f in 0..6 {
                    let width = if resize {
                        width - 7.0 * f as f32
                    } else {
                        width
                    };
                    app.width = width;
                    let limits = Limits::new(Size::ZERO, Size::new(width, height));
                    let t = Instant::now();
                    // Else each frame moves the selection, as arrow keys do.
                    if drag {
                        let by = Vector::new(-3.0 * f as f32, 0.0);
                        let _ = app.update(Message::TableDrag(by));
                    } else {
                        app.list.select(at + f);
                    }
                    let mut el = view(&app);
                    let built = t.elapsed();
                    let tr = tree.get_or_insert_with(|| Tree::new(el.as_widget()));
                    tr.diff(el.as_widget());
                    let diffed = t.elapsed();
                    let node = el.as_widget_mut().layout(tr, &r, &limits);
                    let laid = t.elapsed();
                    el.as_widget().draw(
                        tr,
                        &mut r,
                        &iced::Theme::Light,
                        &Style::default(),
                        Layout::new(&node),
                        mouse::Cursor::Unavailable,
                        &Rectangle::new(iced::Point::ORIGIN, Size::new(width, height)),
                    );
                    let drawn = t.elapsed();
                    let _ = iced::advanced::renderer::Headless::screenshot(
                        &mut r,
                        Size::new(width as u32, height as u32),
                        1.0,
                        Color::WHITE,
                    );
                    let shot = t.elapsed();
                    frames.push((
                        built,
                        diffed - built,
                        laid - diffed,
                        drawn - laid,
                        shot - drawn,
                    ));
                }
                let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
                let (b, d, l, dr, s) = frames[0];
                let steady = &frames[1..];
                let med = |k: fn(
                    &(
                        std::time::Duration,
                        std::time::Duration,
                        std::time::Duration,
                        std::time::Duration,
                        std::time::Duration,
                    ),
                ) -> std::time::Duration| {
                    let mut v: Vec<f64> = steady.iter().map(|f| ms(k(f))).collect();
                    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    v[v.len() / 2]
                };
                println!(
                    "frame_cost\t{label}\t{n}\titems {:.1} ms\tfirst: view {:.1} diff {:.1} layout {:.1} draw {:.1} raster {:.1}\tsteady: view {:.2} diff {:.2} layout {:.2} draw {:.2} raster {:.2}",
                    ms(make), ms(b), ms(d), ms(l), ms(dr), ms(s),
                    med(|f| f.0), med(|f| f.1), med(|f| f.2), med(|f| f.3), med(|f| f.4),
                );
            }
        }
    }
}
