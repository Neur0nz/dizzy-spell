//! One row of the results: a line of the table, a cell for each of its columns; on a phone the
//! name with its matches, a few of the columns under it, and one at the row's right end.

use super::*;
use crate::pressed_at::pressed_at;
use iced::widget::{column, Stack};
use iced::Size;
use std::borrow::Cow;
use std::rc::Rc;

/// The gap after an icon, and between the parts of a line that is no row of the table.
pub(crate) const COL_GAP: f32 = tk::SPACE_MD;
/// The size and date of such a line.
pub(crate) const SIZE_W: f32 = Column::Size.facts().default;
const DATE_W: f32 = Column::Modified.facts().default;

fn item_icon<'a>(t: Tokens, item: &Item) -> El<'a> {
    if item.page {
        let gear = icons::glyph(Glyph::Settings, t.ink_muted);
        return icon(gear, tk::sizes().icon);
    }
    file_icon(t, &item.row.path, item.row.is_dir, &item.row.ext)
}

/// The lead of a row high enough for pictures: a photo's own, `size` square (`thumbs`), and its
/// type's icon, centred in the same square, until the picture is made or if it cannot be.
fn item_lead<'a>(t: Tokens, item: &Item, size: f32) -> El<'a> {
    if !crate::thumbs::wanted(&item.row.path, item.row.is_dir) {
        return item_icon(t, item);
    }
    match crate::thumbs::get(&item.row) {
        Some(h) => iced::widget::image(h).width(size).height(size).into(),
        None => container(item_icon(t, item))
            .width(size)
            .height(size)
            .center(size)
            .into(),
    }
}

/// An entry's icon at `BIG_ICON` for the preview of a file with nothing to show: the
/// system's where it is a vector, our own by type otherwise, since the system's pictures are
/// drawn for row size and would blur.
pub(crate) fn big_icon<'a>(t: Tokens, item: &Item) -> El<'a> {
    let r = &item.row;
    let own = (!item.page).then(|| fileicons::get(&r.path, r.is_dir, &r.ext));
    let picture = match own.flatten().and_then(|i| i.on(t.dark)) {
        _ if item.page => icon(icons::glyph(Glyph::Settings, t.ink_muted), BIG_ICON),
        Some(Native::Vector(h)) => icon(h, BIG_ICON),
        _ => icon(icons::file(r.is_dir, &r.ext, t.dark), BIG_ICON),
    };
    container(picture)
        .padding(Padding::ZERO.top(tk::SPACE_XL).bottom(tk::SPACE_LG))
        .into()
}

/// The icon in the preview of a file with nothing to show.
const BIG_ICON: f32 = 64.0;

/// How a phone's one-line row splits its width, in pixels: the name's, and the folder's
/// (none when it is left out).
struct Fit {
    name_px: f32,
    folder_px: Option<f32>,
}

/// `fixed` is everything in the row but the name and the folder: the icon, what is
/// after them and the spacing between all of them. `folder`, the person chose to see it.
fn fit_row(item: &Item, inner: f32, fixed: f32, folder: bool) -> Fit {
    let avail = (inner - fixed).max(0.0);
    let natural = sans_width(&item.name, tk::sizes().body);
    let share = avail * tk::NAME_SHARE;
    let folder_room = avail - natural.min(share) - COL_GAP;
    if !folder || item.folder.is_empty() || folder_room < tk::FOLDER_MIN {
        // No room for the folder beside a long name: it stays in the preview and tooltip.
        return Fit {
            name_px: avail,
            folder_px: None,
        };
    }
    Fit {
        name_px: share,
        folder_px: Some(folder_room),
    }
}

/// A row's name in at most `room` pixels. It is cut to fit by an estimate of its width, and
/// clipped at `room` where the estimate is short (a script the estimate guesses at), so
/// the columns after it never move or shrink. A name that is cut is whole in its tooltip.
fn name_text<'a>(t: Tokens, item: &'a Item, room: f32) -> El<'a> {
    let size = tk::sizes().body;
    let whole = !fit::fits(&item.name, room, |g| sans_width(g, size));
    let line = container(name_line(t, item, room))
        .max_width(room)
        .clip(true);
    whole_over(t, line, whole.then(|| data::name_shown(&item.name)))
}

/// The name, cut to fit `room` by the estimate, its match highlighted.
fn name_line<'a>(t: Tokens, item: &'a Item, room: f32) -> El<'a> {
    rich_text(name_spans(t, item, room))
        .size(tk::sizes().body)
        .wrapping(Wrapping::None)
        .into()
}

/// The spans of `name_line`.
fn name_spans(t: Tokens, item: &Item, room: f32) -> Vec<Span<'static, (), iced::Font>> {
    let rtl = item.name.chars().any(is_rtl);
    let pieces = fit_name(&item.name, &item.hits, room, tk::sizes().body);
    let pieces = if rtl { marked(pieces) } else { pieces };
    spans(t, pieces, t.ink)
}

/// A line of a file's text, in `ink`, the words that were looked for in it marked as a match in a
/// name is, and cut to show the first of them in `room` pixels: then the line is whole in its tooltip.
fn quote_line<'a>(t: Tokens, item: &Item, quote: &'a str, room: f32, ink: Color) -> El<'a> {
    let size = tk::sizes().caption;
    let width = |g: &str| sans_width(g, size);
    let whole = (width(quote) > room).then_some(quote.into());
    if item.quote_hits.is_empty() {
        return whole_over(t, label(quote, size, ink), whole);
    }
    let pieces = fit::line_in(quote, &item.quote_hits, room, width);
    let line = rich_text(spans(t, pieces, ink))
        .size(size)
        .wrapping(Wrapping::None);
    whole_over(t, line, whole)
}

/// The pieces of a line of text in `ink`, those that matched marked.
fn spans(t: Tokens, pieces: Vec<fit::Piece>, ink: Color) -> Vec<Span<'static, (), iced::Font>> {
    // The selected row is told by its tint and accent bar, not by its name: the match stays
    // the only semibold text in it.
    let font = sans();
    // In a script whose letters join or reorder, a word cut into pieces (by a zero-width
    // space, or by a change of weight, which starts a new shaping run) loses its joins and
    // shows vowel signs on dotted circles. A match in such a word keeps the row's weight,
    // which keeps the word one run, and is marked by the highlight alone: colour and
    // background do not split a run. One in a word of other letters beside it does not.
    let last = pieces.len().saturating_sub(1);
    // Whether the piece at `i` and the next are cut apart: beside a match, unless their letters
    // join. The last ends anyway.
    let cut: Vec<bool> = (0..pieces.len())
        .map(|i| {
            let (here, next) = (&pieces[i], pieces.get(i + 1));
            let first = next.and_then(|p| p.text.chars().next());
            (here.hit || next.is_some_and(|p| p.hit))
                && !here.text.chars().next_back().is_some_and(joins)
                && !first.is_some_and(joins)
        })
        .collect();
    pieces
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            // The text shaper takes one weight per word, so a match inside a word would
            // carry its semibold on to the rest of the word. A zero-width space between
            // pieces ends the word without showing anything.
            let mut text = p.text;
            let bold = cut[i] && (i == 0 || cut[i - 1]) && !text.chars().any(joins);
            if i < last && cut[i] {
                text.push('\u{200b}');
            }
            if !p.hit {
                return span(text).color(ink).font(font);
            }
            // The match: semibold on a soft highlight, in every row (but see above).
            // The patched `span_bounds` (vendor/README.md) puts the highlight on the matched
            // letters in right-to-left and mixed-direction names too.
            span(text)
                .color(t.match_ink)
                .font(if bold { SANS_SEMIBOLD } else { font })
                .background(t.match_bg)
                .border(styles::hit_edge(t, false))
        })
        .collect()
}

fn is_rtl(c: char) -> bool {
    data::is_rtl(c)
}

/// The pieces of a cut name with right-to-left letters, with the marks of `data::name_shown`:
/// the stem isolated, the extension after it. A piece that holds both is split in two.
fn marked(pieces: Vec<fit::Piece>) -> Vec<fit::Piece> {
    let whole: String = pieces.iter().map(|p| p.text.as_str()).collect();
    let at = data::extension_at(&whole).unwrap_or(whole.len());
    let mut out: Vec<fit::Piece> = Vec::with_capacity(pieces.len() + 1);
    let mut pos = 0;
    // The index of the last piece of the stem.
    let mut stem_end = 0;
    for p in pieces {
        let end = pos + p.text.len();
        if pos < at && at < end {
            let (a, b) = p.text.split_at(at - pos);
            out.push(fit::Piece {
                text: a.to_string(),
                hit: p.hit,
            });
            stem_end = out.len() - 1;
            out.push(fit::Piece {
                text: b.to_string(),
                hit: p.hit,
            });
        } else {
            if end <= at {
                stem_end = out.len();
            }
            out.push(p);
        }
        pos = end;
    }
    if let Some(first) = out.first_mut() {
        first.text.insert(0, data::FSI);
        first.text.insert(0, data::LRM);
    }
    if let Some(p) = out.get_mut(stem_end) {
        p.text.push(data::PDI);
    }
    out
}

/// The short date in a narrow window. "14 Nov 2023", the longest, is 11 characters of Plex
/// Mono at 12px: 79.2px.
const SHORT_DATE: f32 = Column::Modified.facts().min;

/// A date's column where the results' table lays out none, at the caption size of `s`.
pub(crate) fn long_date(s: tk::Sizes) -> f32 {
    (DATE_W * s.caption / tk::MEASURED_AT).ceil()
}

/// `SHORT_DATE` at the caption size of `s`.
pub(crate) fn short_date(s: tk::Sizes) -> f32 {
    (SHORT_DATE * s.caption / tk::MEASURED_AT).ceil()
}

/// A result row whose copies, if any, are not shown (the tests' rows), as high as its place in
/// a new window's list: on a touch screen a phone's, `short` as `App::short` says.
#[cfg(test)]
pub(crate) fn result_row<'a>(
    t: Tokens,
    item: &'a Item,
    i: usize,
    selected: bool,
    inner: f32,
    short: bool,
) -> El<'a> {
    let mut app = App::blank(engine::Engine::new(Vec::new()));
    (app.width, app.height) = (400.0, if short { 135.0 } else { 800.0 });
    app.list.touch = crate::system::touch();
    app.list.touch_row = app.touch_row();
    let look = Look::of(&app, inner);
    let height = look.height(item, selected);
    result_row_with(t, item, i, selected, inner, &look, height, false)
}

/// As `result_row`, `height` high, `open` while the copies of its group show under it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn result_row_with<'a>(
    t: Tokens,
    item: &'a Item,
    i: usize,
    selected: bool,
    inner: f32,
    look: &Look,
    height: f32,
    open: bool,
) -> El<'a> {
    let chip = (item.copies > 1).then_some((Message::ToggleCopies(i), open));
    let click = Message::Click(i);
    let at = RowAt::List(i);
    let b = row_button_with(t, item, at, selected, inner, look, height, click, chip);
    let look = look.clone();
    let b = crate::a11y::selectable(b, selected, move || spoken(item, &look, height));
    mouse_area(b).on_right_press(Message::RowMenu(i)).into()
}

/// A result row `height` high as a screen reader reads it: its name, then what shows of it, in the
/// table's order, a value with its column's title where it says nothing by itself: "report.pdf,
/// PDF, in Documents, 2.1 MB, Created 14 Nov 2023".
pub(crate) fn spoken(item: &Item, look: &Look, height: f32) -> String {
    let mut said = vec![item.name.clone()];
    let mut shown: Vec<Column> = match &look.fields {
        Fields::Table { layout, .. } => layout.cells.iter().map(|c| c.column).collect(),
        Fields::Phone { under, end } => under.iter().copied().chain([*end]).collect(),
    };
    if look.folder_under(height) {
        shown.insert(0, Column::Folder);
    }
    // Where it has no column, the icon tells the type.
    if !shown.contains(&Column::Type) {
        said.push(item.type_label.clone());
    }
    for c in shown {
        // A date in full, whatever there is room for.
        let value = item.field(c, false);
        said.push(match c {
            Column::Name => continue,
            _ if value.is_empty() => continue,
            Column::Folder if item.page => value.into(),
            Column::Folder => format!("in {value}"),
            Column::Size | Column::Type | Column::Marks => value.into(),
            _ => format!("{} {value}", c.facts().title),
        });
    }
    if let Some(q) = item.quote.as_ref().filter(|q| !q.is_empty()) {
        said.push(format!("\"{q}\""));
    }
    if item.copies > 1 {
        said.push(copies_words(item.copies));
    }
    if item.copy {
        said.push("another copy".into());
    }
    said.retain(|s| !s.is_empty());
    said.join(", ")
}

/// A row over the list (a top hit, one of the other reading's), at `at` and `height` high, as a
/// button that sends `press`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn row_button<'a>(
    t: Tokens,
    item: &'a Item,
    at: RowAt,
    selected: bool,
    inner: f32,
    look: &Look,
    height: f32,
    press: Message,
) -> El<'a> {
    row_button_with(t, item, at, selected, inner, look, height, press, None)
}

/// `row`, a line `height` tall, with a short accent bar at its edge when it is the selected
/// one, so it stands apart from the row under the pointer by shape as well as by tint. Every
/// row has the bar, unseen where it is not selected: a row that changed shape as the
/// selection moved would lose its widget state (a press under way) and have its tree built
/// anew.
pub(crate) fn with_mark<'a>(
    t: Tokens,
    row: impl Into<El<'a>>,
    height: f32,
    selected: bool,
) -> Stack<'a, Message> {
    let mark =
        container(Space::new().width(SELECTED_MARK).height(tk::ROW * 0.5)).style(styles::bar(
            if selected {
                t.spell
            } else {
                Color::TRANSPARENT
            },
            SELECTED_MARK / 2.0,
        ));
    iced::widget::stack![
        row.into(),
        container(mark).height(height).align_y(Alignment::Center)
    ]
}

/// The part of a row's bottom edge that the mouse can drag: under its icon, up to its name.
fn edge_of(look: &Look) -> Size {
    Size::new(tk::ROW_PAD + look.lead + tk::SPACE_XS, 5.0)
}
/// How far up or down a press there goes before it is a drag, and no click on the row.
const EDGE_SLACK: f32 = 3.0;

/// `row`, the line of the table at `at`, `height` high, with a bottom edge that the mouse drags to
/// make the rows higher or lower (`App::grab`). While it does, its height stands beside the
/// pointer. For a finger there is no such edge: it scrolls.
pub(crate) fn with_edge<'a>(
    t: Tokens,
    mut row: Stack<'a, Message>,
    at: RowAt,
    height: f32,
    look: &Look,
) -> El<'a> {
    if crate::system::touch() {
        return row.into();
    }
    let held = look.holds(at);
    if held {
        row = row.push(height_label(t, height, edge_of(look).width));
    }
    // None while another part of the table is dragged over it.
    let edge = if look.drags && !held {
        Size::ZERO
    } else {
        edge_of(look)
    };
    pressed_at(row, move |p| Message::TableGrab(Grip::Row(at, height), p))
        .after(Vector::new(f32::INFINITY, EDGE_SLACK))
        .bottom_edge(edge, t.spell)
        .on_drag(Message::TableDrag)
        .on_release(Message::BarRelease)
        .held(held.then_some(Interaction::ResizingVertically))
        .into()
}

/// "36 px" over the middle of the edge of a row `height` high, right of the `reach` where the mouse
/// has it, and over all that is drawn there. In the window's last pixels it stays above its end.
fn height_label<'a>(t: Tokens, height: f32, reach: f32) -> El<'a> {
    let words = label(crate::app::menus::pixels(height), tk::CAPTION, t.ink);
    let words = container(words)
        .padding([tk::SPACE_XXS, tk::SPACE_MD])
        .style(styles::panel(t, tk::RADIUS_MD));
    iced::widget::float(words)
        .translate(move |at, window| {
            let end = window.y + window.height - at.height;
            let y = (at.y + height - at.height / 2.0).min(end);
            Vector::new(reach + tk::SPACE_MD, (y - at.y).round())
        })
        .into()
}

/// How far an opened group's copies sit in from the rows: an icon's width and a gap, so
/// that their icons line up under the group's name.
const COPY_INDENT: f32 = tk::ICON + COL_GAP;

/// The words on a row's copies chip: their number. They stay while the copies show, so that
/// the name keeps its room; darker words and the rows under it tell the two apart.
fn copies_words(n: u32) -> String {
    format!("{n} copies")
}

/// The chip after the name of a row that stands for several copies: their number, and a
/// press opens or closes them (`toggle`).
fn copies_chip<'a>(t: Tokens, n: u32, open: bool, toggle: Message) -> El<'a> {
    let s = tk::sizes();
    let ink = if open { t.ink } else { t.ink_muted };
    let chip = button(mid(label(copies_words(n), s.caption, ink)))
        .height(chip_height())
        .padding([0.0, tk::SPACE_SM])
        .on_press(toggle)
        .style(styles::count_chip(t));
    let spoken = if open {
        format!("Hide {n} copies")
    } else {
        format!("Show {n} copies")
    };
    // No room is padded around it to a finger's size: that would make the name's line, and
    // so the row, taller. A tap that misses it selects the row, whose actions menu shows the
    // copies too.
    crate::a11y::named(chip, Role::Button, spoken)
}

fn chip_height() -> f32 {
    tk::sizes().caption + 2.0 * tk::SPACE_XS
}

/// The width the copies chip takes beside the name, its gap included.
fn chip_width(n: u32) -> f32 {
    let s = tk::sizes();
    sans_width(&copies_words(n), s.caption) + 2.0 * tk::SPACE_SM + COL_GAP
}

/// The name in `room`, with the copies chip after it when the row has one: the name gives
/// the chip its room.
fn name_with_chip<'a>(
    t: Tokens,
    item: &'a Item,
    room: f32,
    chip: &Option<(Message, bool)>,
) -> El<'a> {
    match chip {
        Some((toggle, open)) => {
            let w = chip_width(item.copies);
            row![
                name_text(t, item, (room - w).max(0.0)),
                copies_chip(t, item.copies, *open, toggle.clone())
            ]
            .spacing(COL_GAP)
            .align_y(Alignment::Center)
            .into()
        }
        None => name_text(t, item, room),
    }
}

/// As `row_button`, `height` high, with a chip after the name that sends `chip`'s message when
/// the row stands for several copies, which show under it while `chip` says so.
#[allow(clippy::too_many_arguments)]
fn row_button_with<'a>(
    t: Tokens,
    item: &'a Item,
    at: RowAt,
    selected: bool,
    inner: f32,
    look: &Look,
    height: f32,
    press: Message,
    chip: Option<(Message, bool)>,
) -> El<'a> {
    // One being dragged shows as it will once every row has its height, lit as while it is pressed.
    let held = look.holds(at);
    let (content, pad) = match &look.fields {
        Fields::Table { layout, flows } => {
            let row = if held { height } else { look.row };
            let roomy = row >= tk::ROW_TALL && !look.short;
            let content = table_row(t, item, selected, look, layout, *flows, height, roomy, chip);
            (content, 0.0)
        }
        Fields::Phone { under, end } => {
            phone_row(t, item, selected, inner, look, under, *end, height, chip)
        }
    };
    let b = button(mid(content))
        .height(height)
        .width(Length::Fill)
        .padding([pad, tk::ROW_PAD])
        .on_press(press)
        .flat_row(t, tk::RADIUS_MD, selected || held);
    with_edge(t, with_mark(t, b, height, selected), at, height, look)
}

/// The folder's ink, and the quoted line's: `ink_faint` is too faint on the selected row's tint
/// (4:1 in light).
fn faint(t: Tokens, selected: bool) -> Color {
    if selected {
        t.ink_muted
    } else {
        t.ink_faint
    }
}

/// Where a column's cells and its title stand in their places: figures at the end.
pub(crate) fn edge(figures: bool) -> Alignment {
    if figures {
        Alignment::End
    } else {
        Alignment::Start
    }
}

/// A row of the table, `height` high: its cells, laid out as every row's are. A line of the
/// file's text (a search inside files) stands under them. So does the folder where it has no
/// column and the row has the height: the selected row's in a list whose rows are lower, in one of
/// such rows (`roomy`) every row's, under its name, and before a line of the file's text.
///
/// The row is made of the same parts in the same places whatever shows, empty where there is
/// nothing: widgets keep their state (their laid-out text) by place.
#[allow(clippy::too_many_arguments)]
fn table_row<'a>(
    t: Tokens,
    item: &'a Item,
    selected: bool,
    look: &Look,
    layout: &Layout,
    flows: bool,
    height: f32,
    roomy: bool,
    chip: Option<(Message, bool)>,
) -> El<'a> {
    let (s, ink, lead) = (tk::sizes(), faint(t, selected), look.lead);
    // One of an opened group's copies sits in a little, under its group, in the name's cell: the
    // other columns stay in line.
    let indent = if item.copy { COPY_INDENT } else { 0.0 };
    let (name, mut rest) = layout.cells.split_first().expect("Name always shows");
    let name_w = (name.w - indent).max(0.0);
    let end_of_row = layout.cells.last().map_or(0.0, |c| c.x + c.w);
    let width = end_of_row - indent;

    let quote = item.quote.as_deref().filter(|_| !look.short);
    let folder = look.folder_under(height);
    let second = |line: El<'a>| -> El<'a> {
        container(line)
            .padding(Padding::ZERO.top(tk::SPACE_XXS))
            .clip(true)
            .into()
    };
    let under_name =
        (folder && roomy && quote.is_none()).then(|| second(place_label(t, item, name_w, ink)));
    let under_all = match quote {
        Some(q) => {
            let natural = sans_width(&item.folder, s.caption).ceil();
            let room = if folder {
                natural.min(width * QUOTE_FOLDER)
            } else {
                0.0
            };
            let gap = if room > 0.0 { COL_GAP } else { 0.0 };
            let folder = (room > 0.0).then(|| place_label(t, item, room, ink));
            let quote = quote_line(t, item, q, (width - room - gap).max(0.0), ink);
            Some(second(row![or_empty(folder), quote].spacing(gap).into()))
        }
        None => (folder && !roomy).then(|| second(place_label(t, item, width, ink))),
    };
    let beside_name = under_all.is_some() && !roomy;

    // Each cell is clipped to its place, as wide as the layout says. A gap wider than the row's
    // own is inside the place after it, at its start, where words never reach.
    let mut line = Vec::with_capacity(layout.cells.len());
    let chip_w = chip.as_ref().map_or(0.0, |_| chip_width(item.copies));
    let name_cell = container(column![
        name_with_chip(t, item, name_w, &chip),
        or_empty(under_name),
    ])
    .clip(true);
    let mut end = name.x + name.w;
    match rest.split_first() {
        // A page of the settings has no size or date: what it says has all that room.
        Some((f, _)) if item.page => {
            let room = end_of_row - f.x;
            let gap = f.x - end - COL_GAP;
            let place = container(place_label(t, item, room, ink))
                .width(room + gap)
                .padding(Padding::ZERO.left(gap))
                .clip(true);
            line.push(name_cell.width(name_w).into());
            line.push(place.into());
            rest = &[];
        }
        // With no title over it, the folder starts where the name ends rather than far from it.
        Some((f, after)) if flows && f.column == Column::Folder => {
            let natural = sans_width(&item.name, s.body) + chip_w;
            let room = f.x + f.w - indent - natural.min(name_w) - COL_GAP;
            let folder = container(place_label(t, item, room, ink));
            line.push(name_cell.max_width(name_w).into());
            line.push(folder.width(Length::Fill).clip(true).into());
            (rest, end) = (after, f.x + f.w);
        }
        _ => line.push(name_cell.width(name_w).into()),
    }
    for c in rest {
        let gap = c.x - end - COL_GAP;
        end = c.x + c.w;
        let place = container(field(t, item, c.column, layout.short(c), c.w, s, ink))
            .width(c.w + gap)
            .padding(Padding::ZERO.left(gap))
            .align_x(edge(c.column.facts().figures))
            .clip(true);
        line.push(place.into());
    }

    // The icon is beside the name where a second line stands under them all, as it is in a row
    // of one line; else in the middle of the row.
    let icon = if roomy {
        item_lead(t, item, lead)
    } else {
        item_icon(t, item)
    };
    let icon = container(icon)
        .width(indent + lead)
        .padding(Padding::ZERO.left(indent))
        .align_x(Alignment::Center);
    let (icon, align) = if beside_name {
        let line = tk::line(s.body);
        let line = chip.map_or(line, |_| line.max(chip_height()));
        (icon.center_y(line), Alignment::Start)
    } else {
        (icon, Alignment::Center)
    };
    row![
        icon,
        column![
            row(line).spacing(COL_GAP).align_y(Alignment::Center),
            or_empty(under_all),
        ]
    ]
    .spacing(COL_GAP)
    .align_y(align)
    .into()
}

/// How wide the column of `c` in `layout` must be for what `item` has in it to show whole, as
/// `table_row` draws it now; `chip`, the row has a copies chip.
pub(crate) fn natural_width(item: &Item, chip: bool, c: &Cell, layout: &Layout) -> f32 {
    let f = c.column.facts();
    let s = tk::sizes();
    let short = layout.short(c);
    let words = item.field(c.column, short);
    if c.column == Column::Name {
        let indent = if item.copy { COPY_INDENT } else { 0.0 };
        let chip = if chip { chip_width(item.copies) } else { 0.0 };
        return indent + sans_width(&words, s.body) + chip;
    }
    let words = words_width(&words, f.figures, s);
    match f.kind {
        // In less than its default a long date gives way to the short one: that is no fit.
        Kind::Date if !short => words.max(f.default * layout.unit),
        _ => words,
    }
}

/// Where `item` is, cut to fit `room`: a folder keeps its top folders and its last, and what a
/// page of the system's settings says there, a sentence, its start.
fn place_label<'a>(t: Tokens, item: &'a Item, room: f32, ink: Color) -> El<'a> {
    if !item.page {
        return folder_label(t, &item.folder, room, ink);
    }
    words_label(t, item.folder.as_str().into(), room, ink)
}

/// `words` at the caption size, their end cut to fit `room`: then they are whole in their tooltip.
pub(super) fn words_label<'a>(t: Tokens, words: Cow<'a, str>, room: f32, ink: Color) -> El<'a> {
    let size = tk::sizes().caption;
    let width = |g: &str| sans_width(g, size);
    if width(&words) <= room {
        return whole_over(t, label(words, size, ink), None);
    }
    let cut = cut_text(&words, room, Cut::End, width);
    whole_over(t, label(cut, size, ink), Some(words))
}

/// How wide `words` are at the caption size, as a column of `figures` or of words has them.
fn words_width(words: &str, figures: bool, s: tk::Sizes) -> f32 {
    if figures {
        words.chars().count() as f32 * MONO_EM * s.caption
    } else {
        sans_width(words, s.caption)
    }
}

/// What the row has in `column`, cut to fit `room`; a date in its short form where `short`.
fn field<'a>(
    t: Tokens,
    item: &'a Item,
    column: Column,
    short: bool,
    room: f32,
    s: tk::Sizes,
    ink: Color,
) -> El<'a> {
    if column == Column::Folder {
        return place_label(t, item, room, ink);
    }
    let words = item.field(column, short);
    if column.facts().figures {
        // In the tree as the others are: a row's cells keep their state as columns change places.
        return whole_over(t, mono(words, t.ink_muted).size(s.caption), None);
    }
    words_label(t, words, room, ink)
}

/// What stands between two columns in the line under a phone's name.
pub(super) const DOT: &str = " \u{b7} ";

/// The line under a phone's name: its text before the folder, the folder's room, and its text
/// after it. (The folder is a text of its own, cut at its start and drawn from its end.)
#[derive(Debug, PartialEq)]
struct Under {
    before: String,
    folder: Option<f32>,
    after: String,
}

impl Under {
    /// What `item` has in `columns`, in `room` pixels. Of what does not fit, the folder gives way
    /// first, down to the least its column in a table has; then the last goes, whole, and so on.
    /// A value that is wider than the line by itself (an owner's name) keeps none from it.
    fn of(item: &Item, columns: &[Column], room: f32) -> Under {
        let width = |g: &str| sans_width(g, tk::sizes().caption);
        let least = Column::Folder.facts().min * tk::table_unit();
        let folder = |c: &Column| *c == Column::Folder;
        let values = columns.iter().map(|&c| (c, item.field(c, true)));
        let mut values: Vec<(Column, Cow<str>)> = values
            .filter(|(c, v)| !v.is_empty() && (folder(c) || width(v) <= room))
            .collect();
        // What all but the folder take.
        let others = |values: &[(Column, Cow<str>)]| {
            let words = values.iter().filter(|(c, _)| !folder(c));
            let dots = values.len().saturating_sub(1) as f32 * width(DOT);
            words.map(|(_, v)| width(v)).sum::<f32>() + dots
        };
        while values.len() > 1 {
            let of_folder = values.iter().find(|(c, _)| folder(c));
            let of_folder = of_folder.map_or(0.0, |(_, v)| width(v).min(least));
            if others(&values) + of_folder <= room {
                break;
            }
            values.pop();
        }
        // Each value keeps its own direction, and the line the table's.
        let line = |values: &[(Column, Cow<str>)]| {
            let each: Vec<Cow<str>> = values.iter().map(|(_, v)| data::isolated(v)).collect();
            let line = each.join(DOT);
            if data::has_rtl(&line) {
                format!("{}{line}", data::LRM)
            } else {
                line
            }
        };
        let Some(at) = values.iter().position(|(c, _)| folder(c)) else {
            return Under {
                before: line(&values),
                folder: None,
                after: String::new(),
            };
        };
        let (before, after) = (line(&values[..at]), line(&values[at + 1..]));
        let dot = |beside: &str| if beside.is_empty() { "" } else { DOT };
        Under {
            folder: Some(room - others(&values)),
            before: format!("{before}{}", dot(&before)),
            after: format!("{}{after}", dot(&after)),
        }
    }

    /// The line, as wide as it may be; as high as any where it is empty.
    fn line<'a>(self, t: Tokens, item: &'a Item, s: tk::Sizes, ink: Color) -> El<'a> {
        let words = |words: String| {
            let words = (!words.is_empty()).then(|| label(words, s.caption, ink).into());
            or_empty(words)
        };
        let folder = match self.folder {
            Some(room) => place_label(t, item, room, ink),
            None => label("", s.caption, ink).into(),
        };
        let folder = container(folder).clip(true);
        // With nothing after it, it has the rest of the line.
        let folder = match self.folder {
            Some(room) if !self.after.is_empty() => folder.max_width(room),
            _ => folder.width(Length::Fill),
        };
        let line = row![words(self.before), folder, words(self.after)];
        container(line).width(Length::Fill).clip(true).into()
    }
}

/// A row's content on a phone, and the padding over and under it, in a row `height` high and
/// `inner` wide inside its padding: the name, at the right end what it has in the column `end`,
/// and under both what it has in those `under`.
///
/// Every row is tall enough for a finger. A window the soft keyboard leaves short keeps one line
/// a row, so that a few still show.
#[allow(clippy::too_many_arguments)]
fn phone_row<'a>(
    t: Tokens,
    item: &'a Item,
    selected: bool,
    inner: f32,
    look: &Look,
    under: &[Column],
    end: Column,
    height: f32,
    chip: Option<(Message, bool)>,
) -> (El<'a>, f32) {
    let indent = if item.copy { COPY_INDENT } else { 0.0 };
    let inner = inner - indent;
    let ink = faint(t, selected);
    let s = tk::sizes();
    // A search inside files puts a line of the file's text under the row, in place of what is
    // under the name in others.
    let quote = item.quote.as_deref().filter(|_| !look.short);
    let two_lines = quote.is_none() && !look.short;
    let lead = look.lead;
    let f = end.facts();
    let least = (f.min * tk::table_unit()).ceil();
    // Dates have one width, and what is no date is as wide as it is, or as its column at first.
    let end_px = if f.kind == Kind::Date {
        least
    } else {
        let natural = words_width(&item.field(end, true), f.figures, s);
        natural.ceil().min((f.default * tk::table_unit()).ceil())
    };
    let at_end = field(t, item, end, true, end_px, s, ink);
    let fixed = lead + end_px + 3.0 * COL_GAP;
    // The icon is centred on both lines, as in a Material two-line list item.
    let beside = |icon: El<'a>, lines: iced::widget::Column<'a, Message>| -> El<'a> {
        let icon = container(icon).center_x(lead).center_y(Length::Fill);
        let lines = container(lines.spacing(tk::SPACE_XXS)).center_y(Length::Fill);
        row![icon, lines]
            .spacing(COL_GAP)
            .height(height - 2.0 * TALL_PAD)
            .into()
    };
    let content: El = if two_lines {
        let line_px = (inner - lead - COL_GAP).max(0.0);
        // Where the right end would leave the name too little room (large text, a narrow phone),
        // it goes under the name, after the rest, and the name takes the whole line. Whatever a
        // row has there, it is so in all rows.
        let end_under = inner - (lead + least + 3.0 * COL_GAP) < NAME_ROOM_EMS * s.body;
        let lines = if end_under {
            let under = Under::of(item, under, (line_px - end_px - COL_GAP).max(0.0));
            column![
                name_with_chip(t, item, line_px, &chip),
                row![under.line(t, item, s, ink), at_end]
                    .spacing(COL_GAP)
                    .align_y(Alignment::Center),
            ]
        } else {
            column![
                row![
                    name_with_chip(t, item, (inner - fixed).max(0.0), &chip),
                    hfill(),
                    at_end
                ]
                .spacing(COL_GAP)
                .align_y(Alignment::Center),
                Under::of(item, under, line_px).line(t, item, s, ink),
            ]
        };
        beside(item_lead(t, item, lead), lines)
    } else {
        let fit = fit_row(item, inner, fixed, under.contains(&Column::Folder));
        let folder = match fit.folder_px {
            Some(px) => container(place_label(t, item, px, ink)).clip(true),
            None => container(Space::new()),
        };
        let line = row![
            name_with_chip(t, item, fit.name_px, &chip),
            folder.width(Length::Fill),
            container(at_end).width(end_px).align_x(Alignment::End),
        ]
        .spacing(COL_GAP)
        .align_y(Alignment::Center);
        match quote {
            Some(q) => {
                let quote = quote_line(t, item, q, inner - lead - COL_GAP, ink);
                let quote = container(quote).width(Length::Fill).clip(true);
                beside(item_icon(t, item), column![line, quote])
            }
            None => row![item_icon(t, item), line]
                .spacing(COL_GAP)
                .align_y(Alignment::Center)
                .into(),
        }
    };

    let content: El = if indent > 0.0 {
        row![Space::new().width(indent), content].into()
    } else {
        content
    };
    let tall = two_lines || quote.is_some();
    (content, if tall { TALL_PAD } else { 0.0 })
}

/// How result rows are laid out, worked out once for all of them: the list's, and the ones above
/// it (the top hits, the other reading's), which match them.
#[derive(Debug, Clone)]
pub(crate) struct Look {
    fields: Fields,
    /// Whether the window has room for one line a row alone (`App::short`).
    short: bool,
    /// How wide the place for the icon is (`App::lead`).
    pub(crate) lead: f32,
    /// A one-line row (`List::row`), and one with a second line, as every row on a touch screen has
    /// room for (`List::tall_height`).
    row: f32,
    tall: f32,
    /// The row whose edge is dragged and how high that makes it, and whether any part of the table
    /// is dragged.
    dragged: Option<(RowAt, f32)>,
    drags: bool,
}

#[derive(Debug, Clone)]
enum Fields {
    /// The table's cells. With no header over them (`flows`), a folder right after the name starts
    /// where the name ends. (Shared: each row keeps it for a screen reader.)
    Table { layout: Rc<Layout>, flows: bool },
    /// On a phone (`App::phone`), the columns under the name and the one at the right end.
    Phone { under: Rc<[Column]>, end: Column },
}

impl Look {
    /// For rows `inner` wide inside their padding.
    pub(crate) fn of(app: &App, inner: f32) -> Look {
        let fields = match app.phone_fields() {
            Some((under, end)) => Fields::Phone {
                under: under.into(),
                end,
            },
            None => Fields::Table {
                layout: Rc::new(app.table_layout(inner)),
                flows: !app.headed(),
            },
        };
        let tall = app.list.tall_height();
        let touch = crate::system::touch();
        Look {
            fields,
            short: app.short(),
            lead: app.lead(),
            row: if touch { tall } else { app.list.row },
            tall,
            dragged: app.dragged_row(),
            drags: app.drag.is_some(),
        }
    }

    /// The table's cells, but on a phone.
    pub(crate) fn cells(&self) -> Option<&[Cell]> {
        match &self.fields {
            Fields::Table { layout, .. } => Some(&layout.cells),
            Fields::Phone { .. } => None,
        }
    }

    /// Whether a row of the table `height` high has its folder on a second line: where it has no
    /// column.
    fn folder_under(&self, height: f32) -> bool {
        match &self.fields {
            Fields::Table { layout, .. } => {
                height >= tk::ROW_TALL && !self.short && !layout.shows(Column::Folder)
            }
            Fields::Phone { .. } => false,
        }
    }

    /// Whether the edge of the row at `at` is dragged.
    fn holds(&self, at: RowAt) -> bool {
        self.dragged.is_some_and(|(row, _)| row == at)
    }

    /// The height of a row over the list: that of one like it there, or what the mouse makes it.
    pub(crate) fn height_at(&self, at: RowAt, item: &Item, selected: bool) -> f32 {
        match self.dragged {
            Some((row, h)) if row == at => h,
            _ => self.height(item, selected),
        }
    }

    /// The height of a row that has no place in the list to fill: that of one like it there.
    fn height(&self, item: &Item, selected: bool) -> f32 {
        let tall = match &self.fields {
            Fields::Table { layout, .. } => {
                item.quote.is_some() || (selected && layout.dropped.contains(&Column::Folder))
            }
            Fields::Phone { .. } => true,
        };
        if tall {
            self.tall
        } else {
            self.row
        }
    }
}

/// How much of the line under a row of the table its folder takes at the most, before a line of the
/// file's text.
const QUOTE_FOLDER: f32 = 0.4;

/// A name beside the row's right end gets at least this many ems of the row (about 18 letters);
/// with less, what stands there goes under it (`phone_row`).
pub(super) const NAME_ROOM_EMS: f32 = 10.0;

/// A window shorter than this, on a touch screen, is short (`App::short`): a phone on its
/// side with the soft keyboard up (about 135 dp). A phone upright with the keyboard up has
/// more than 400.
pub(crate) const SHORT_BELOW: f32 = 280.0;

/// A result row in a short window: one line, a little under a finger's 48 dp so that two
/// rows show under the query in a phone's landscape with the keyboard up.
pub(crate) fn short_row() -> f32 {
    SHORT_ROW.max(tk::line(tk::sizes().body) + 2.0 * tk::SPACE_SM)
}
const SHORT_ROW: f32 = 40.0;

/// The width of the selected row's accent bar.
pub(crate) const SELECTED_MARK: f32 = 3.0;

/// The padding above and below a phone's two lines.
const TALL_PAD: f32 = tk::SPACE_XS;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use appcore::columns::Table;
    use iced::advanced::layout::{Limits, Node};
    use iced::advanced::widget::Tree;
    use iced::{Pixels, Size};

    const CAPS: &str = "QUARTERLY-BOARD-MEETING-MINUTES-APPROVED-BY-THE-AUDIT-COMMITTEE-WITH-ALL-SIGNATURES-AND-STAMPS-FINAL.DOCX";
    const WIDE: &str = "WMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWMWM-final.txt";

    /// A row on its own in the table of `app`, whose list is as wide as the window.
    fn table_row_of(app: &App, it: &Item, selected: bool) -> (Node, Layout) {
        let (_, inner) = row_width(app.width, app.content_max());
        let look = Look::of(app, inner);
        let height = look.height(it, selected);
        let row = result_row_with(app.tokens, it, 0, selected, inner, &look, height, false);
        (lay(row, inner + 2.0 * tk::ROW_PAD), app.table_layout(inner))
    }

    /// Where the cells of a table's row start and end, as its layout counts: from after the icon.
    fn table_cells(row: &Node) -> Vec<(f32, f32)> {
        let [_, lines] = cells(row) else {
            panic!("an icon and its lines: {row:?}")
        };
        let line = &lines.children()[0];
        let left = lines.bounds().x + line.bounds().x - tk::ICON - COL_GAP;
        let place = |c: &Node| (left + c.bounds().x, left + c.bounds().x + c.size().width);
        line.children().iter().map(place).collect()
    }

    fn every_column() -> Table {
        Table {
            columns: Column::ALL.to_vec(),
            ..Table::default()
        }
    }

    /// A name shows whole in the width `natural_width` gives it, beside its chip and past its
    /// inset, and is cut in any less.
    #[test]
    fn a_name_is_whole_in_its_natural_width_and_no_less() {
        let layout = table_window(Table::default(), 1000.0).table_now();
        let look = |w| Cell {
            column: Column::Name,
            x: 0.0,
            w,
            min: 120.0,
            max: 4000.0,
        };
        for (name, copies, copy) in [
            ("notes-1.txt", 1, false),
            (CAPS, 1, true),
            (CAPS, 12, false),
            ("דוח שנתי.docx", 3, false),
        ] {
            let mut it = item(name, "/home/ada", "");
            (it.copies, it.copy) = (copies, copy);
            let chip = copies > 1;
            let natural = natural_width(&it, chip, &look(200.0), &layout);
            let inset = if copy { COPY_INDENT } else { 0.0 };
            let chip = if chip { chip_width(copies) } else { 0.0 };
            let shown = |w: f32| -> String {
                let spans = name_spans(tk::LIGHT, &it, w - inset - chip);
                let all: String = spans.iter().map(|s| &*s.text).collect();
                all.chars()
                    .filter(|c| !matches!(*c, '\u{200b}' | data::FSI | data::LRM | data::PDI))
                    .collect()
            };
            // A column is made as wide in whole pixels.
            assert_eq!(shown(natural + 0.01), it.name);
            assert_ne!(shown(natural - 1.0), it.name, "{name}");
        }
    }

    #[test]
    fn a_row_is_read_as_it_shows_in_the_table_s_order() {
        let said = |columns: &[Column], row: f32, selected: bool, change: &dyn Fn(&mut Item)| {
            let table = Table {
                columns: columns.to_vec(),
                row,
                ..Table::default()
            };
            let app = table_window(table, 1900.0);
            let look = Look::of(&app, row_width(1900.0, app.content_max()).1);
            let list::Slot::Item(it) = app.list.slot(1) else {
                panic!("a row")
            };
            let mut it = it.clone();
            change(&mut it);
            spoken(&it, &look, look.height(&it, selected))
        };
        let as_is = |it: &mut Item| it.row.flags = Some(engine::Flags::READONLY);
        let new = &Table::default().columns[..];
        assert_eq!(
            said(new, 28.0, true, &as_is),
            "notes-1.txt, Text, in /home, 121 KB, Modified 14 Nov 2023"
        );
        let mut all = Column::ALL.to_vec();
        all[1..].reverse();
        assert_eq!(
            said(&all, 28.0, false, &as_is),
            "notes-1.txt, Read-only, Owner ada, Last opened 15 Apr 2022, Created 14 Nov 2023, \
             Extension txt, Text, Modified 14 Nov 2023, 121 KB, in /home"
        );
        // What has no column is not read, but for the folder where it stands under the name.
        let few = [Column::Name, Column::Size];
        assert_eq!(said(&few, 28.0, false, &as_is), "notes-1.txt, Text, 121 KB");
        let under = "notes-1.txt, Text, in /home, 121 KB";
        assert_eq!(said(&few, 56.0, false, &as_is), under);
        // Nothing is said of what the row does not have, and the rest is said last.
        let other = |it: &mut Item| {
            (it.row.owner, it.row.flags, it.copies) = (None, Some(0), 3);
            it.quote = Some("a line".into());
        };
        assert_eq!(
            said(
                &[Column::Name, Column::Owner, Column::Marks],
                56.0,
                false,
                &other
            ),
            "notes-1.txt, Text, in /home, \"a line\", 3 copies"
        );
    }

    /// Of a phone's row what shows is read, the right end last, and a date in full there too.
    #[test]
    fn a_phone_s_row_is_read_as_it_shows() {
        let said = |columns: &[Column], sorted: Column| {
            let table = Table {
                columns: columns.to_vec(),
                ..Table::default()
            };
            let mut app = touch_window(table, Size::new(390.0, 800.0), 1.0);
            app.order = crate::Order::by(sorted);
            let look = Look::of(&app, row_width(390.0, app.content_max()).1);
            let mut it = full_item("notes-1.txt", "/home", "notes");
            it.row.flags = Some(engine::Flags::READONLY);
            spoken(&it, &look, app.list.row_height(1))
        };
        let new = &Table::default().columns[..];
        let as_new = "notes-1.txt, Text, in /home, 121 KB, Modified 14 Nov 2023";
        assert_eq!(said(new, Column::Name), as_new);
        assert_eq!(
            said(new, Column::Size),
            "notes-1.txt, Text, in /home, Modified 14 Nov 2023, 121 KB"
        );
        let all: Vec<Column> = Column::ALL.into_iter().rev().collect();
        let all = [&[Column::Name], &all[..9]].concat();
        assert_eq!(
            said(&all, Column::Created),
            "notes-1.txt, Text, Read-only, Owner ada, Last opened 15 Apr 2022, \
             Created 14 Nov 2023"
        );
    }

    #[test]
    fn every_cell_is_where_the_layout_says_whatever_the_row_holds() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.05;
        for (table, width) in [Table::default(), every_column()]
            .into_iter()
            .flat_map(|t| [450.0, 720.0, 1000.0, 1900.0].map(|w| (t.clone(), w)))
        {
            let app = table_window(table, width);
            for (name, folder) in [
                ("a.txt", "/"),
                (CAPS, ""),
                (WIDE, "/home/ada/Documents/board"),
            ] {
                for (selected, copy, copies) in [
                    (false, false, 1),
                    (true, false, 1),
                    (false, true, 1),
                    (false, false, 12),
                ] {
                    let mut it = item(name, folder, "final");
                    (it.copy, it.copies) = (copy, copies);
                    let made = format!("{width}, {name}, {selected}, {copy}, {copies}");
                    let (node, layout) = table_row_of(&app, &it, selected);
                    let places = table_cells(&node);
                    assert_eq!(places.len(), layout.cells.len(), "{made}");
                    // A copy sits in by its name alone.
                    let indent = if copy { COPY_INDENT } else { 0.0 };
                    assert!(near(places[0].0, indent), "{made}: {places:?}");
                    for (c, (start, end)) in layout.cells.iter().zip(&places) {
                        let made = format!("{made}: {c:?} at {start} to {end}");
                        assert!(near(*end, c.x + c.w), "{made}");
                        assert!(end - start >= c.w - indent - 0.05, "{made}");
                    }
                    for pair in places.windows(2) {
                        assert!(pair[1].0 - pair[0].1 >= COL_GAP - 0.05, "{made}: {pair:?}");
                    }
                    // The estimate alone fits a Latin name: the clip cuts nothing away.
                    let room = layout.cells[0].w - indent;
                    let whole = lay(name_line(app.tokens, &it, room), 10_000.0);
                    assert!(whole.size().width <= room, "{made}: {whole:?} > {room}");
                }
            }
        }
    }

    /// From 44 px on a row starts with a place for a photo's picture, a square as high as the row
    /// allows, and other rows have their icon in the middle of it: names stay in line.
    #[test]
    fn high_rows_have_a_wider_place_for_their_icon() {
        for (row, lead) in [
            (24.0, 16.0),
            (43.0, 16.0),
            (44.0, 32.0),
            (56.0, 44.0),
            (72.0, 60.0),
        ] {
            let table = Table {
                row,
                ..Table::default()
            };
            let app = table_window(table, 1000.0);
            for name in ["a.txt", "a.jpg"] {
                let (node, _) = table_row_of(&app, &item(name, "/home", ""), false);
                let [place, lines] = cells(&node) else {
                    panic!("an icon and its lines: {node:?}")
                };
                let icon = place.children()[0].bounds();
                let made = format!("{row}, {name}: {place:?}");
                assert_eq!(place.size().width, lead, "{made}");
                assert_eq!((icon.width, icon.center_x()), (16.0, lead / 2.0), "{made}");
                assert_eq!(lines.bounds().x, lead + COL_GAP, "{made}");
            }
        }
    }

    /// The folders in the results of `app`, whose rows are all in one folder: where they are.
    fn folders(app: &App) -> Vec<iced::Rectangle> {
        let texts = placed_in(results(app, app.width), Size::new(app.width, 500.0));
        let folder = texts.into_iter().filter(|(s, _)| s == "/home");
        folder.map(|(_, at)| at).collect()
    }

    /// Where the names start in rows with room for one line.
    const NAME_AT: f32 = tk::LIST_PAD + tk::ROW_PAD + tk::ICON + COL_GAP;

    #[test]
    fn a_folder_with_no_room_for_its_column_shows_under_the_selected_name() {
        let mut app = table_window(Table::default(), 500.0);
        for selected in [0, 3] {
            app.list.select(selected);
            app.fit_list();
            assert_eq!(app.list.row_height(selected), tk::ROW_TALL);
            let at = folders(&app);
            assert_eq!(at.len(), 1, "{at:?}");
            assert_eq!(at[0].x, NAME_AT);
            let row = tk::HEADER + app.list.top(selected) as f32;
            assert!(at[0].y > row + tk::ROW / 2.0, "{at:?}");
            assert!(at[0].y + at[0].height < row + tk::ROW_TALL, "{at:?}");
        }
        // With room, and with no such column in the table, no row is tall.
        app.width = 1000.0;
        app.fit_list();
        assert_eq!(app.list.row_height(3), tk::ROW);
        assert_eq!(folders(&app).len(), 5);
        app.width = 500.0;
        app.table.columns.retain(|&c| c != Column::Folder);
        app.fit_list();
        assert_eq!(app.list.row_height(3), tk::ROW);
        assert!(folders(&app).is_empty());
    }

    /// Where a line of the file's text has the second line, the folder stands before it.
    #[test]
    fn a_quoted_row_has_its_folder_whether_there_is_a_column_or_not() {
        for (width, column) in [(1000.0, true), (500.0, false)] {
            let mut app = table_window(Table::default(), width);
            app.list.quotes = true;
            let quoted = |i: usize| Item {
                quote: Some("a line of its text".into()),
                ..item(&format!("notes-{i}.txt"), "/home", "notes")
            };
            app.list.put(0, (0..5).map(quoted).collect(), 5);
            app.fit_list();
            let texts = placed_in(results(&app, width), Size::new(width, 500.0));
            let of = |words: &str| -> Vec<iced::Rectangle> {
                let found = texts.iter().filter(|(s, _)| s == words);
                found.map(|(_, at)| *at).collect()
            };
            let (folders, quotes) = (of("/home"), of("a line of its text"));
            assert_eq!((folders.len(), quotes.len()), (5, 5), "{width}: {texts:?}");
            for (folder, quote) in folders.iter().zip(quotes) {
                let made = format!("{width}: {folder:?}, {quote:?}");
                if column {
                    assert_eq!(quote.x, NAME_AT, "{made}");
                    assert!(folder.y < quote.y, "{made}");
                } else {
                    assert_eq!((folder.x, folder.y), (NAME_AT, quote.y), "{made}");
                    let gap = quote.x - folder.x - folder.width;
                    assert!((gap - COL_GAP).abs() < 1.5, "{made}");
                }
            }
        }
    }

    #[test]
    fn high_rows_have_a_folder_without_a_column_on_a_second_line() {
        let with = Table::default();
        let without = Table {
            columns: vec![Column::Name, Column::Size],
            ..Table::default()
        };
        for (h, below) in [(28.0, false), (43.0, false), (44.0, true), (64.0, true)] {
            for (table, width, column) in [
                (&with, 1000.0, true),
                (&with, 500.0, false),
                (&without, 1000.0, false),
            ] {
                let mut app = table_window(
                    Table {
                        row: h,
                        ..table.clone()
                    },
                    width,
                );
                app.list.select(4);
                app.fit_list();
                let made = format!("{h}, {width} wide, {:?}", app.table.columns);
                let at = folders(&app);
                let row = |i| tk::HEADER + app.list.top(i) as f32;
                if column {
                    assert_eq!(at.len(), 5, "{made}");
                    // In the middle of a row of one line.
                    let middle = at[0].center_y() - row(0);
                    assert!((middle - h / 2.0).abs() < 1.0, "{made}: {middle}");
                } else if below {
                    assert_eq!(at.len(), 5, "{made}");
                    for (i, at) in at.iter().enumerate() {
                        let name = NAME_AT - tk::ICON + app.lead();
                        assert_eq!(at.x, name, "{made}");
                        // Its line and the name's, in the middle of the row together.
                        let end = (at.y + at.height - row(i)) - h / 2.0;
                        let lines = tk::line(tk::BODY) + tk::SPACE_XXS + at.height;
                        assert!((end - lines / 2.0).abs() < 1.0, "{made}: {end}");
                    }
                } else {
                    let selected = usize::from(app.table.columns.contains(&Column::Folder));
                    assert_eq!(at.len(), selected, "{made}");
                }
            }
        }
    }

    #[test]
    fn with_no_header_a_folder_starts_where_its_name_ends() {
        let mut app = table_window(Table::default(), 1000.0);
        let names = ["a.txt", "notes of the last meeting.txt"];
        let rows = names.map(|n| item(n, "/home", ""));
        app.list.put(0, rows.to_vec(), 2);
        let at = folders(&app);
        assert_eq!(at[0].x, at[1].x, "a column, under its title");
        app.table.full.header = false;
        for (it, at) in rows.iter().zip(folders(&app)) {
            let name = lay(name_line(app.tokens, it, 500.0), 500.0).size();
            let gap = at.x - NAME_AT - name.width;
            assert!((gap - COL_GAP).abs() < 0.1, "{}: {gap}", it.name);
        }
        // Not where another column stands between the two.
        app.table.columns = vec![Column::Name, Column::Size, Column::Folder];
        let at = folders(&app);
        assert_eq!(at[0].x, at[1].x);
    }

    #[test]
    fn rows_are_as_wide_as_the_fit_assumes() {
        // At the widest and in a narrow window, with and without a scrollbar, and a list far
        // longer than the view.
        for width in [1600.0, 1000.0, 700.0] {
            for n in [3, 200, 5_000_000] {
                let mut app = App::blank(engine::Engine::new(Vec::new()));
                app.first.saved.clear();
                app.width = width;
                app.list.height = 600.0;
                app.list.set_total(n);
                let shown = n.min(list::PAGE);
                app.list.put(
                    0,
                    (0..shown)
                        .map(|i| item(&format!("notes-{i}.txt"), "/home/ada", ""))
                        .collect(),
                    list::PAGE,
                );
                let mut el = results(&app, width);
                let mut tree = Tree::new(el.as_widget());
                let node = el.as_widget_mut().layout(
                    &mut tree,
                    &renderer(),
                    &Limits::new(Size::ZERO, Size::new(width, 600.0)),
                );
                // The slots: a row each, or nothing.
                let slots = slots(&node).expect("the row slots");
                let rows: Vec<&Node> = slots.iter().filter(|n| n.size().width > 0.0).collect();
                let in_view = (600.0 / tk::ROW).ceil() as usize;
                assert_eq!(rows.len(), n.min(in_view), "{width}, {n} rows");
                for r in rows {
                    assert_eq!(
                        r.size().width,
                        row_width(width, app.content_max()).0,
                        "{width}, {n} rows"
                    );
                    assert_eq!(r.bounds().x, tk::LIST_PAD);
                }
            }
        }
    }

    #[test]
    fn a_wide_name_never_squeezes_the_date_in_a_narrow_window() {
        for (width, selected) in [(450.0, false), (450.0, true), (700.0, false), (700.0, true)] {
            for name in [CAPS, WIDE] {
                let app = table_window(Table::default(), width);
                let it = item(name, "/home/ada/Documents/board", "final");
                let (node, layout) = table_row_of(&app, &it, selected);
                assert!(layout.short_dates, "{width}");
                let words = lay(mono(it.short(), app.tokens.ink_muted).into(), 500.0);
                let (start, end) = *table_cells(&node).last().unwrap();
                let made = format!("{width}, {name}: {start} to {end}, {words:?}");
                assert!(end - start >= words.size().width, "{made}");
                let (_, inner) = row_width(width, app.content_max());
                assert!(end <= inner - tk::ICON - COL_GAP + 0.05, "{made}");
            }
        }
    }

    /// What a row cuts short shows whole over it where the pointer comes to rest, and only that.
    #[test]
    fn a_cut_value_is_whole_in_its_tooltip() {
        let folder = "/srv/projects/2026/physics/experiments/antiproton-papers/sight";
        let quote = "The antiprotons were cooled for a minute, and then for another. ".repeat(2);
        let mut app = table_window(Table::default(), 700.0);
        let mut rows = vec![item(CAPS, folder, ""), item("a.txt", folder, "")];
        rows[1].quoted(Some(quote.clone()), &data::words("another"));
        app.list.expect_quotes(true);
        app.list.put(0, rows, 2);
        let mut live = Live::new(app);
        live.settle();
        // (Texts with a match in them do not say where they are: the name is at the row's start and
        // the quote under it.)
        let texts = live.texts();
        let mut folders = texts.iter().filter(|(s, _)| s.contains("/…/"));
        let [first, second] = [(); 2].map(|()| folders.next().unwrap().1);
        let (_, size) = texts.iter().find(|(s, _)| s.ends_with("KB")).unwrap();
        let under = second.y + second.height + 10.0;
        let cases = [
            ((NAME_AT + 10.0, first.center_y()), Some(CAPS)),
            ((first.x + 10.0, first.center_y()), Some(folder)),
            ((NAME_AT + 10.0, second.center_y()), None),
            ((NAME_AT + 10.0, under), Some(&*quote)),
            ((size.x + 10.0, size.center_y()), None),
        ];
        for ((x, y), whole) in cases {
            live.go(x, y);
            assert_eq!(live.whole(), None, "not at once: {whole:?}");
            live.settle();
            assert_eq!(live.whole().as_deref(), whole);
        }
    }

    /// The tooltip goes with a key, a press, the wheel, and when something else comes under the
    /// pointer, and is not back until that moves.
    #[test]
    fn a_cut_value_s_tooltip_waits_for_the_pointer_to_move() {
        let named = |last: &str| {
            let folder = format!("/srv/projects/2026/physics/experiments/antiproton-papers/{last}");
            let name = |i| format!("notes-{i}.txt");
            let rows = (0..5).map(|i| item(&name(i), &folder, ""));
            rows.collect::<Vec<_>>()
        };
        let mut app = table_window(Table::default(), 700.0);
        app.list.put(0, named("sight"), 5);
        let mut live = Live::new(app);
        live.settle();
        let texts = live.texts();
        let (_, at) = texts.iter().find(|(s, _)| s.contains("/…/")).unwrap();
        let (x, y) = (at.x + 10.0, at.center_y());
        let key = iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Character("a".into()),
            modified_key: iced::keyboard::Key::Character("a".into()),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::KeyA),
            location: iced::keyboard::Location::Standard,
            modifiers: iced::keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        };
        type Close<'a> = (&'a str, &'a dyn Fn(&mut Live));
        let closes: [Close; 4] = [
            ("a key", &|live| {
                live.event(iced::Event::Keyboard(key.clone()));
            }),
            ("a press", &|live| {
                live.press(x, y);
                live.release();
            }),
            ("the wheel", &|live| {
                live.wheel(x, y, 0.0);
            }),
            ("other results", &|live| {
                live.app.list.put(0, named("other"), 5);
            }),
        ];
        for (what, close) in closes {
            live.go(x, y);
            live.settle();
            assert!(live.whole().is_some(), "before {what}");
            close(&mut live);
            assert_eq!(live.whole(), None, "{what}");
            live.settle();
            assert_eq!(live.whole(), None, "{what}, the pointer lying still");
        }
        // Nor does one open under a drag, from the row or from the search field, which takes the
        // press.
        for (from_x, from_y) in [(x, y), (100.0, 30.0)] {
            live.press(from_x, from_y);
            live.go(x + 1.0, y);
            live.settle();
            assert_eq!(live.whole(), None, "a drag from {from_x}, {from_y}");
            live.release();
        }
    }

    #[test]
    fn a_wide_script_folder_fits_its_slot_and_keeps_its_end() {
        let t = tk::LIGHT;
        let folder = "/home/tanaka/ドキュメント/プロジェクト/2026年度/設計資料/顧客向け提案書/最終版/四半期取締役会議事録";
        for room in [160.0, 220.0, 320.0, 500.0] {
            let shown = lay(folder_label(t, folder, room, t.ink_faint), 10_000.0);
            assert!(shown.size().width <= room, "{room}: {}", shown.size().width);
            let fitted = fit::folder_in(folder, room, |g| sans_width(g, tk::CAPTION));
            assert!(fitted.ends_with("四半期取締役会議事録"), "{fitted}");
        }
    }

    #[test]
    fn a_match_in_a_joining_script_keeps_the_word_whole() {
        let t = tk::LIGHT;
        let font = |s: &Span<'static, (), iced::Font>| s.font;
        // Arabic: "كتب" in "مكتبة"; Devanagari: "कित" in "किताब".
        for (name, word) in [
            ("مكتبة-2026.pdf", "كتب"),
            ("किताब.pdf", "\u{915}\u{93f}\u{924}"),
        ] {
            let mut it = item(name, "/home/ada", "");
            it.hits = data::hits(&it.name, &[word.to_string()]);
            let spans = name_spans(t, &it, 400.0);
            assert!(spans.len() > 1, "{name}: the match is its own span");
            assert!(spans.iter().all(|s| !s.text.contains('\u{200b}')), "{name}");
            assert!(spans.iter().all(|s| font(s) == font(&spans[0])), "{name}");
            assert!(
                spans
                    .iter()
                    .any(|s| s.color != spans[0].color || s.highlight.is_some()),
                "{name}: the match shows"
            );
        }
        // A Latin word in such a name is cut as in any other.
        let mut it = item("تقرير report.pdf", "/home/ada", "");
        it.hits = data::hits(&it.name, &["report".to_string()]);
        let spans = name_spans(t, &it, 400.0);
        let hit = spans.iter().find(|s| s.text.starts_with("report"));
        assert_eq!(hit.expect("the match").font, Some(SANS_SEMIBOLD));
        // Latin keeps its semibold match, ended by a zero-width space.
        let it = item("tsconfig.json", "/home/ada", "config");
        let spans = name_spans(t, &it, 400.0);
        assert_eq!(spans[0].text, "ts\u{200b}");
        assert_eq!(spans[1].font, Some(SANS_SEMIBOLD));
    }

    /// The highlight boxes of the match in a row's name for `query`, laid out as the row
    /// lays it out, each as the text of the glyphs it covers, left to right. A box must
    /// start and end at glyph edges.
    fn boxed(name: &str, query: &str) -> Vec<String> {
        use iced::advanced::text::{self, Paragraph as _};
        type P = <iced::Renderer as iced::advanced::text::Renderer>::Paragraph;

        renderer(); // Loads the window's fonts.
        let mut it = item(name, "/home/ada", "");
        it.hits = data::hits(&it.name, &data::words(query));
        let spans = name_spans(tk::LIGHT, &it, 400.0);
        let p = P::with_spans(text::Text {
            content: spans.as_slice(),
            bounds: Size::new(f32::INFINITY, 40.0),
            size: Pixels(tk::BODY),
            line_height: text::LineHeight::default(),
            font: sans(),
            align_x: text::Alignment::Default,
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        });
        // The visible glyphs, left to right: text, left and right edge.
        let run = p.buffer().layout_runs().next().expect("one line");
        let mut glyphs: Vec<(&str, f32, f32)> = run
            .glyphs
            .iter()
            .filter(|g| g.w > 0.0)
            .map(|g| (&run.text[g.start..g.end], g.x, g.x + g.w))
            .collect();
        glyphs.sort_by(|a, b| a.1.total_cmp(&b.1));
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        let hit = spans
            .iter()
            .position(|s| s.highlight.is_some())
            .expect("a highlighted match");
        p.span_bounds(hit)
            .iter()
            .map(|r| {
                let inside: Vec<_> = glyphs
                    .iter()
                    .filter(|g| g.1 >= r.x - 0.01 && g.2 <= r.x + r.width + 0.01)
                    .collect();
                let (Some(first), Some(last)) = (inside.first(), inside.last()) else {
                    panic!("{name}: box {r:?} covers no glyph");
                };
                assert!(
                    near(first.1, r.x),
                    "{name}: box {r:?} starts inside a glyph"
                );
                assert!(
                    near(last.2, r.x + r.width),
                    "{name}: box {r:?} ends inside a glyph"
                );
                inside.iter().map(|g| g.0).collect()
            })
            .collect()
    }

    #[test]
    fn the_highlight_box_covers_the_matched_letters() {
        // Hebrew reads right to left, so a box's letters show here reversed.
        // English, as before: one box on the match.
        assert_eq!(boxed("tsconfig.json", "config"), ["config"]);
        assert_eq!(boxed("report-final.pdf", "final"), ["final"]);
        // Hebrew only: a match at the start of the stem holds the bidi marks, which used to
        // put a box of no width at the left end of the name.
        assert_eq!(boxed("קובץ (2).txt", "קובץ"), ["ץבוק"]);
        assert_eq!(boxed("קובץ שלום.txt", "שלום"), ["םולש"]);
        assert_eq!(boxed("קובץ שלום.txt", "קובץ"), ["ץבוק"]);
        assert_eq!(boxed("מקובץ.pdf", "קובץ"), ["ץבוק"]);
        assert_eq!(boxed("שלום.text", "text"), ["text"]);
        // Mixed: English and Hebrew words in one name.
        assert_eq!(boxed("report שלום.pdf", "שלום"), ["םולש"]);
        assert_eq!(boxed("report שלום.pdf", "report"), ["report"]);
        // A match across a change of direction is two stretches on screen: "t" at the end
        // of "report", and "ש" at the right end of the Hebrew word.
        assert_eq!(boxed("reportשלום.pdf", "tש"), ["t", "ש"]);
        // Arabic keeps its words whole (see `name_spans`) and gets the box as well.
        assert_eq!(boxed("مكتبة-2026.pdf", "كتب"), ["بتك"]);
    }

    /// With large text a phone's row gives the name its whole line, and puts the date under
    /// it after the folder, whole and inside the row.
    #[test]
    fn large_text_puts_the_date_under_the_name() {
        crate::system::set_touch_for_test(true);
        crate::system::set_text_scale_for_test(2.0);
        let t = tk::LIGHT;
        let s = tk::sizes();
        let it = item(CAPS, "/home/ada/Documents/board", "final");
        let inner = inner_for(411.0);
        let node = lay(
            result_row(t, &it, 0, false, inner, false),
            inner + 2.0 * tk::ROW_PAD,
        );
        assert_eq!(node.size().height, s.row_tall);
        let lines = &cells(&node)[1];
        let lines = cells(lines);
        let name = lines[0].bounds();
        assert!(
            name.width >= 0.8 * (inner - s.icon - COL_GAP),
            "the name has {} of {inner}",
            name.width
        );
        let under = cells(&lines[1]);
        let date = under.last().unwrap().bounds();
        let whole = lay(mono(it.short(), t.ink_muted).size(s.caption).into(), 500.0);
        assert!(date.width >= whole.size().width - 0.5, "{date:?}");
        assert!(lines[1].bounds().y > name.y);
        crate::system::set_text_scale_for_test(1.0);
        // At the default size the date stays beside the name.
        assert!(
            inner - s.icon - short_date(tk::sizes()) - 3.0 * COL_GAP
                >= NAME_ROOM_EMS * tk::sizes().body
        );
        crate::system::set_touch_for_test(false);
    }

    /// The texts of the results of `app` with their places in the list. (A name is not one.)
    fn on_rows(app: &App) -> Vec<(String, iced::Rectangle)> {
        placed_in(results(app, app.width), Size::new(app.width, app.height))
    }

    /// With the folder alone under the name, a phone's rows have the date at the right end, or,
    /// where the name needs all of its line, under it too.
    #[test]
    fn a_phone_s_rows_of_a_folder_and_a_date() {
        let long = "/home/ada/Documents/Finance/2026/Quarterly/Reports/Published/Final";
        let near = "/home/ada/Documents";
        // Two rows' folders and dates, from their left and from the list's top.
        for (width, height, text, folders, dates) in [
            (
                360.0,
                780.0,
                1.0,
                [
                    (near, 64.0, 40.3),
                    ("/home/ada/Documents/Finance/…/Final", 64.0, 104.3),
                ],
                [(245.6, 18.8), (245.6, 82.8)],
            ),
            (
                700.0,
                900.0,
                1.0,
                [(near, 64.0, 40.3), (long, 64.0, 104.3)],
                [(585.6, 18.8), (585.6, 82.8)],
            ),
            (
                320.0,
                700.0,
                1.0,
                [
                    ("…/ada/Documents", 64.0, 40.3),
                    ("/home/ada/…/Final", 64.0, 104.3),
                ],
                [(205.6, 40.3), (205.6, 104.3)],
            ),
            (
                411.0,
                900.0,
                1.3,
                [
                    ("/home/…/Documents", 64.0, 46.7),
                    ("/home/ada/…/Final", 64.0, 122.7),
                ],
                [(268.9, 46.7), (268.9, 122.7)],
            ),
            (
                320.0,
                700.0,
                2.0,
                [("…s", 64.0, 61.1), ("…l", 64.0, 164.1)],
                [(113.2, 61.1), (113.2, 164.1)],
            ),
            // A short window's one line.
            (
                840.0,
                135.0,
                1.0,
                [
                    (near, 130.2, 16.9),
                    ("/home/ada/Documents/…/Final", 420.8, 56.9),
                ],
                [(725.6, 16.9), (725.6, 56.9)],
            ),
        ] {
            let table = Table {
                columns: vec![Column::Name, Column::Folder, Column::Modified],
                ..Table::default()
            };
            let mut app = touch_window(table, Size::new(width, height), text);
            let name = "Quarterly-report-with-a-very-long-name-approved-by-the-board-final-v3.docx";
            let rows = [("report.pdf", near), (name, long)].map(|(n, f)| item(n, f, "report"));
            app.list.put(0, rows.to_vec(), 2);
            let texts = on_rows(&app);
            assert_eq!(texts.len(), 4, "{width}, {text}: {texts:?}");
            let dates = dates.map(|(x, y)| ("14 Nov 2023", x, y));
            for (words, x, y) in folders.into_iter().chain(dates) {
                let found = texts
                    .iter()
                    .any(|(s, at)| s == words && (at.x - x).abs() < 0.1 && (at.y - y).abs() < 0.1);
                assert!(found, "{width}, {text}: {words:?} at {x}, {y} in {texts:?}");
            }
        }
    }

    /// The line under a name, its folder shown by the room it has, with what `item` has.
    fn line_of(item: &Item, columns: &[Column], room: f32) -> String {
        let u = Under::of(item, columns, room);
        let folder = u.folder.map(|px| {
            let whole = sans_width(&item.field(Column::Folder, true), tk::sizes().caption);
            if px >= whole {
                "<folder>"
            } else {
                "<cut>"
            }
        });
        format!("{}{}{}", u.before, folder.unwrap_or(""), u.after)
    }

    #[test]
    fn the_line_under_a_name_has_the_columns_in_order_with_a_dot_between() {
        use Column::*;
        let mut file = full_item("notes.txt", "/home/ada/Documents", "");
        file.row.flags = Some(engine::Flags::READONLY);
        for (columns, line) in [
            (&[Folder][..], "<folder>"),
            (&[Folder, Size, Type], "<folder> · 121 KB · Text"),
            (&[Size, Folder, Owner], "121 KB · <folder> · ada"),
            (&[Type, Created, Folder], "Text · 14 Nov 2023 · <folder>"),
            (&[Extension, Marks, Opened], "txt · Read-only · 15 Apr 2022"),
            (&[], ""),
        ] {
            assert_eq!(line_of(&file, columns, 600.0), line, "{columns:?}");
        }
        // What a row does not have leaves nothing: a folder's size, a date nobody knows, an owner
        // whose name could not be read, a drive's own folder.
        let mut bare = full_item("Documents", "", "");
        (bare.row.is_dir, bare.size) = (true, String::new());
        (bare.row.owner, bare.row.flags, bare.row.created) = (None, None, None);
        for (columns, line) in [
            (&[Folder][..], ""),
            (&[Folder, Size, Opened], "15 Apr 2022"),
            (&[Opened, Size, Folder], "15 Apr 2022"),
            (&[Opened, Owner, Created], "15 Apr 2022"),
            (&[Size, Owner, Created], ""),
        ] {
            assert_eq!(line_of(&bare, columns, 600.0), line, "{columns:?}");
        }
        // Each keeps its own direction, and the line starts at its left whatever comes first.
        file.row.owner = Some("עדה".into());
        let line = "\u{200e}\u{2068}עדה\u{2069} · 121 KB";
        assert_eq!(line_of(&file, &[Owner, Size], 600.0), line);
    }

    /// Of what does not fit, the folder is cut first, but to no less than its column's least;
    /// then the last goes, and so on, never half of one.
    #[test]
    fn what_does_not_fit_under_a_name_gives_way_whole_but_for_the_folder() {
        use Column::*;
        let folder = "/home/ada/Documents/Finance/2026/Quarterly/Reports";
        let mut file = full_item("notes.txt", folder, "");
        crate::system::set_touch_for_test(true);
        for text in [1.0, 2.0] {
            crate::system::set_text_scale_for_test(text);
            let said = |columns: &[Column], room: f32| line_of(&file, columns, room * text);
            let three = [Folder, Size, Owner];
            for (room, line) in [
                (500.0, "<folder> · 121 KB · ada"),
                (300.0, "<cut> · 121 KB · ada"),
                (200.0, "<cut> · 121 KB · ada"),
                (160.0, "<cut> · 121 KB"),
                (100.0, "<cut>"),
                (20.0, "<cut>"),
            ] {
                assert_eq!(said(&three, room), line, "{room}, {text}");
            }
            let last = [Size, Owner, Folder];
            for (room, line) in [
                (200.0, "121 KB · ada · <cut>"),
                (160.0, "121 KB · ada"),
                (60.0, "121 KB"),
                (10.0, "<cut>"),
            ] {
                assert_eq!(said(&last, room), line, "{room}, {text}");
            }
        }
        // One that no line has room for is left out, and the rest stay.
        file.row.owner = Some("someone-with-a-very-long-name@example-domain.org".into());
        crate::system::set_text_scale_for_test(1.0);
        assert_eq!(line_of(&file, &[Owner, Size, Type], 200.0), "121 KB · Text");
        assert_eq!(
            line_of(&file, &[Size, Owner, Folder], 200.0),
            "121 KB · <cut>"
        );
    }

    /// Whatever the table, the order, the window and the text's size: nothing in a phone's row runs
    /// into anything else or out of it, and what the rows are ordered by stands whole at the end.
    #[test]
    fn a_phone_s_row_has_room_for_all_it_shows() {
        let orders = [Column::Modified, Column::Size, Column::Owner, Column::Marks];
        let mut under = 0;
        for (text, width) in [1.0, 1.3, 2.0]
            .into_iter()
            .flat_map(|t| [320.0, 390.0, 700.0].map(|w| (t, w)))
        {
            for (table, sorted) in [Table::default(), every_column()]
                .iter()
                .flat_map(|t| orders.map(|o| (t, o)))
            {
                let mut app = touch_window(table.clone(), Size::new(width, 800.0), text);
                app.order = crate::Order::by(sorted);
                let mut rows = [
                    full_item("a.txt", "/home/ada/Documents/Finance/2026/Quarterly", ""),
                    full_item(CAPS, "/", ""),
                    full_item("דוח שנתי.docx", "/home/ada/מסמכים/כספים/2026", ""),
                ];
                for r in &mut rows {
                    r.row.flags = Some(engine::Flags::READONLY);
                }
                rows[1].row.owner = Some("someone-with-a-very-long-name@example.org".into());
                app.list.put(0, rows.to_vec(), 3);
                let made = format!("{width}, {text}, by {sorted:?}, {:?}", table.columns);
                let edge = tk::LIST_PAD + row_width(width, app.content_max()).0 - tk::ROW_PAD;
                for (i, it) in rows.iter().enumerate() {
                    let top = app.list.top(i) as f32;
                    let row = top..top + app.list.row_height(i);
                    let texts = on_rows(&app).into_iter();
                    let mut texts: Vec<_> = texts
                        .filter(|(s, at)| !s.is_empty() && row.contains(&at.center_y()))
                        .collect();
                    let end = it.field(sorted, true);
                    let at_edge = texts
                        .iter()
                        .find(|(_, at)| (at.x + at.width - edge).abs() < 0.6);
                    let (words, at) = at_edge.unwrap_or_else(|| panic!("{made}: {texts:?}"));
                    let cut = words.strip_suffix('…').is_some_and(|w| end.starts_with(w));
                    let owner = i == 1 && sorted == Column::Owner;
                    assert!(*words == end || owner && cut, "{made}: {words:?}");
                    under += usize::from(at.y > row.start + app.list.row_height(i) / 2.0 - 4.0);
                    texts.sort_by(|a, b| (a.1.y, a.1.x).partial_cmp(&(b.1.y, b.1.x)).unwrap());
                    for (s, at) in &texts {
                        assert!(
                            at.y >= row.start && at.y + at.height <= row.end,
                            "{made}: {s}"
                        );
                        assert!(at.x >= NAME_AT - 0.1, "{made}: {s} at {at:?}");
                        assert!(at.x + at.width <= edge + 0.6, "{made}: {s} at {at:?}");
                    }
                    for pair in texts.windows(2) {
                        let ((_, a), (_, b)) = (&pair[0], &pair[1]);
                        let beside = (a.y - b.y).abs() < 1.0;
                        assert!(!beside || a.x + a.width <= b.x + 0.6, "{made}: {pair:?}");
                    }
                }
            }
        }
        assert!(under > 50, "the end stood under the name {under} times");
    }

    /// Names stand in one line whatever the rows are: a photo's picture has as much room as an
    /// icon. Large rows are higher by as much as the picture in them is, and keep their lines in the
    /// middle.
    #[test]
    fn a_phone_s_large_rows_give_the_height_to_the_picture() {
        crate::thumbs::on_for_test();
        for (text, normal) in [(1.0, 64.0), (2.0, 103.0)] {
            for large in [false, true] {
                let table = Table {
                    large,
                    ..Table::default()
                };
                let app = touch_window(table, Size::new(390.0, 800.0), text);
                let high = normal + if large { tk::TOUCH_ROW_MORE } else { 0.0 };
                assert_eq!(app.list.row_height(0), high);
                let look = Look::of(&app, row_width(390.0, app.content_max()).1);
                let lead = tk::TOUCH_LEAD + if large { tk::TOUCH_ROW_MORE } else { 0.0 };
                for name in ["a.txt", "a.jpg"] {
                    let it = item(name, "/home", "");
                    assert_eq!(look.height(&it, false), high);
                    let row = result_row_with(app.tokens, &it, 0, false, 366.0, &look, high, false);
                    let node = lay(row, 390.0);
                    let [icon, lines] = cells(&node) else {
                        panic!("an icon and its lines: {node:?}")
                    };
                    assert_eq!(icon.size().width, lead, "{name}, {high}");
                    assert_eq!(lines.bounds().x, lead + COL_GAP, "{name}, {high}");
                    let middle = lines.children()[0].bounds().center_y() + TALL_PAD;
                    assert!(
                        (middle - high / 2.0).abs() < 0.6,
                        "{name}, {high}: {middle}"
                    );
                }
            }
        }
        // A short window's rows have one line, and no picture to grow.
        let table = Table {
            large: true,
            ..Table::default()
        };
        let app = touch_window(table, Size::new(840.0, 135.0), 1.0);
        assert_eq!(app.list.row_height(0), SHORT_ROW);
    }
}
