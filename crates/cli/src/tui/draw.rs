//! The screen: `App` as cells. The query, what Tab offers, the titles, the list, and a bottom
//! line that says what the index knows and which keys act.

use super::look::Look;
use super::preview::Body;
use super::state::{App, HomeLine, Index, Pane, LIST_TOP, WIDE};
use super::text::{self, Glyph};
use appcore::actions::TRASH;
use appcore::columns::Column;
use appcore::data::Item;
use appcore::home::Home;
use appcore::{counted, group};
use engine::Count;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::style::{Modifier, Style};
use ratatui::Frame;
use unicode_bidi::Level;

/// Where text starts, after the bar of the selected row.
const LEFT: u16 = 3;
const SIZE: u16 = 9;
const DATE: u16 = 15;
/// The widest a name gets before the folder takes the rest.
const NAME: u16 = 60;

pub fn draw(app: &App, look: &Look, frame: &mut Frame) {
    let area = frame.area();
    let mut page = Page {
        buf: frame.buffer_mut(),
        w: area.width,
        h: area.height,
    };
    if page.w < 8 || page.h < 2 {
        return;
    }
    let caret = query(app, look, &mut page);
    under_query(app, look, &mut page);
    if app.home() {
        home(app, look, &mut page);
    } else {
        let mut list = Page {
            buf: page.buf,
            w: app.list_width().min(area.width),
            h: page.h,
        };
        results(app, look, &mut list);
        if let Some(pane) = &app.pane {
            preview(app, pane, look, &mut page);
        }
    }
    bottom(app, look, &mut page);
    let caret = menu(app, look, &mut page).unwrap_or((caret, 0));
    frame.set_cursor_position(Position::from(caret));
}

/// The cells, written to a line at a time and never past the edges.
struct Page<'a> {
    buf: &'a mut Buffer,
    w: u16,
    h: u16,
}

impl Page<'_> {
    /// Write `s` at `x` up to `end`; the column after it. What a cell had of a background stays
    /// under a style that names none.
    fn put(&mut self, x: u16, y: u16, end: u16, s: &str, style: Style) -> u16 {
        let end = end.min(self.w);
        if y >= self.h || x >= end {
            return x;
        }
        self.buf.set_stringn(x, y, s, usize::from(end - x), style).0
    }

    /// Write `s` so that it ends before `end`.
    fn put_right(&mut self, end: u16, y: u16, s: &str, style: Style) {
        let x = end.saturating_sub(text::width(s) as u16);
        self.put(x, y, end, s, style);
    }

    fn fill(&mut self, y: u16, style: Style) {
        self.fill_from(0, self.w, y, style);
    }

    fn fill_from(&mut self, x: u16, end: u16, y: u16, style: Style) {
        for x in x..end.min(self.w) {
            if let Some(cell) = self.buf.cell_mut((x, y)) {
                cell.set_style(style);
            }
        }
    }

    /// Forget what these cells had, their colours too.
    fn clear(&mut self, x: u16, y: u16, end: u16) {
        for x in x..end.min(self.w) {
            if let Some(cell) = self.buf.cell_mut((x, y)) {
                cell.reset();
            }
        }
    }
}

/// The query line; the column of the caret.
fn query(app: &App, look: &Look, page: &mut Page) -> u16 {
    page.put(1, 0, 2, "›", look.glass);
    let count = found(app);
    let mut end = page.w.saturating_sub(1);
    // The words matter more than their count.
    if page.w >= 40 {
        page.put_right(end, 0, &count, look.muted);
        end -= text::width(&count) as u16 + 2;
    }
    let mut x = LEFT;
    if let Some(folder) = &app.line.scope {
        let place = appcore::data::place_path(folder);
        let place = text::folder(&appcore::data::shown(&place), usize::from(end / 3));
        // The caret keeps a cell after it.
        x = page.put(
            x,
            0,
            end - 2,
            &format!("in {place}"),
            look.filter.patch(look.muted),
        ) + 1;
    }
    let room = usize::from(end.saturating_sub(x));
    let typed = &app.line.text;
    let glyphs = text::visual(typed, Some(Level::ltr()));
    let caret = text::caret(&glyphs, app.caret);
    if typed.is_empty() {
        page.put(x, 0, end, "Search files, or : for a filter", look.faint);
        return x;
    }
    // A query longer than its line scrolls with the caret.
    let mut skip = (caret + 1).saturating_sub(room);
    let filters = engine::query::filter_words(typed);
    let start = x;
    for g in &glyphs {
        let w = g.width();
        if skip > 0 {
            skip = skip.saturating_sub(w);
            continue;
        }
        let word = filters.iter().find(|f| f.word.contains(&g.at.start));
        let style = match word {
            Some(f) if g.at.start < f.names_end => look.filter.patch(look.muted),
            Some(_) => look.filter.patch(look.ink),
            None => look.ink,
        };
        x = page.put(x, 0, end, &g.text, style);
    }
    // After a word that reads from the right its rest would show on the wrong side.
    let rtl = glyphs.iter().any(|g| g.rtl);
    if let Some(rest) = app
        .line
        .ghost()
        .filter(|_| !rtl && app.caret == typed.len())
    {
        page.put(x, 0, end, &rest, look.faint);
    }
    let before = (caret + 1).saturating_sub(room);
    start + (caret - before) as u16
}

fn found(app: &App) -> String {
    if app.home() {
        return app.names.map_or(String::new(), |n| counted(n, "name"));
    }
    match app.count {
        Some(Count::Exact(n)) => counted(n, "result"),
        Some(Count::AtMost(n)) => format!("up to {}", group(n)),
        None => String::new(),
    }
}

/// What is wrong with the query, or what Tab writes in.
fn under_query(app: &App, look: &Look, page: &mut Page) {
    let end = page.w - 1;
    if let Some(why) = &app.error {
        page.put(LEFT, 1, end, &appcore::data::shown(why), look.danger);
        return;
    }
    let Some((offer, at, _)) = app.line.suggestions() else {
        return;
    };
    let mut x = LEFT;
    for (i, c) in offer.choices.iter().enumerate() {
        let label = in_order(&appcore::data::shown(&c.label));
        // Whole ones only, with room for the key.
        if x + text::width(&label) as u16 + 5 > end {
            break;
        }
        let style = if i == at { look.accent } else { look.faint };
        x = page.put(x, 1, end, &label, style) + 2;
    }
    if x > LEFT {
        page.put(x, 1, end, "Tab", look.muted);
    }
}

fn in_order(s: &str) -> String {
    text::visual(s, None).into_iter().map(|g| g.text).collect()
}

/// Where the columns are: the name from `LEFT` to `name`, the folder up to `folder` (none in a
/// narrow terminal), and where the size and the date end.
struct Columns {
    name: u16,
    folder: Option<(u16, u16)>,
    size: u16,
    date: Option<u16>,
}

fn columns(w: u16, previews: bool) -> Columns {
    let right = w.saturating_sub(2);
    if w < WIDE && !previews {
        return Columns {
            name: right.saturating_sub(SIZE + 1),
            folder: None,
            size: right,
            date: None,
        };
    }
    let size = right - DATE - 2;
    // The preview says where the selected file is.
    if previews {
        return Columns {
            name: size - SIZE - 1,
            folder: None,
            size,
            date: Some(right),
        };
    }
    let flex = size - SIZE - 2 - LEFT;
    let name = LEFT + (flex / 2).min(NAME);
    Columns {
        name,
        folder: Some((name + 2, size - SIZE - 2)),
        size,
        date: Some(right),
    }
}

/// The line of a row that Enter acts on.
fn mark_selected(look: &Look, page: &mut Page, y: u16) {
    page.fill(y, look.selected);
    page.put(0, y, 1, "▌", look.accent);
}

fn results(app: &App, look: &Look, page: &mut Page) {
    let at = columns(page.w, app.previews());
    titles(app, look, page, &at);
    let last = page.h - 1;
    if app.reach() == 0 {
        let says = match &app.index {
            Index::Opening => "Opening the index…".into(),
            Index::Reading(n) => format!("Reading the folders… {} so far", counted(*n, "name")),
            Index::Failed(why) => why.clone(),
            // An error says enough on its own line; the first rows are a moment away.
            Index::Ready(_) if app.error.is_some() || app.busy() => return,
            Index::Ready(_) => "Nothing matches. Esc clears the words.".into(),
        };
        page.put(LEFT, LIST_TOP + 1, page.w - 1, &says, look.muted);
        return;
    }
    let mut y = LIST_TOP;
    for i in app.top..app.reach() {
        if y >= last {
            break;
        }
        let on = i == app.selected;
        if on {
            mark_selected(look, page, y);
        }
        // A row not read yet leaves its line empty.
        let item = app.row(i);
        if let Some(item) = item {
            row(app, item, on, look, page, y, &at);
        }
        y += 1;
        if on && app.two_lines() && y < last {
            mark_selected(look, page, y);
            if let Some(item) = item {
                second_line(item, look, page, y);
            }
            y += 1;
        }
    }
}

fn titles(app: &App, look: &Look, page: &mut Page, at: &Columns) {
    if page.h <= LIST_TOP {
        return;
    }
    page.fill(2, look.band);
    let title = |c: Column| {
        let name = c.facts().title;
        if app.order.column != c {
            return (name.to_string(), look.muted);
        }
        let way = if app.order.descending { '↓' } else { '↑' };
        (
            format!("{way} {name}"),
            look.ink.add_modifier(Modifier::BOLD),
        )
    };
    let (s, style) = title(Column::Name);
    page.put(LEFT, 2, at.name, &s, style);
    if let Some((from, to)) = at.folder {
        let (s, style) = title(Column::Folder);
        page.put(from, 2, to, &s, style);
    }
    let (s, style) = title(Column::Size);
    page.put_right(at.size, 2, &s, style);
    if let Some(end) = at.date {
        let (s, style) = title(Column::Modified);
        page.put_right(end, 2, &s, style);
    }
    // An order by a column that has no title here.
    let shown = match app.order.column {
        Column::Name | Column::Size => true,
        Column::Folder => at.folder.is_some(),
        Column::Modified => at.date.is_some(),
        _ => false,
    };
    if !shown {
        page.put(LEFT + 6, 2, at.name, app.order.label(), look.ink);
    }
}

fn row(app: &App, item: &Item, on: bool, look: &Look, page: &mut Page, y: u16, at: &Columns) {
    name(app, item, on, look, page, y, at.name);
    if let Some((from, to)) = at.folder {
        let folder = text::folder(&item.folder, usize::from(to - from));
        page.put(
            from,
            y,
            to,
            &folder,
            if on { look.muted } else { look.faint },
        );
    }
    page.put_right(at.size, y, &item.size, look.muted);
    if let Some(end) = at.date {
        page.put_right(end, y, &item.modified(), look.muted);
    }
}

/// The name from `LEFT`, cut to end before `end`; a folder's ends in a slash. What went to the
/// trash is struck out.
fn name(app: &App, item: &Item, on: bool, look: &Look, page: &mut Page, y: u16, end: u16) {
    let slash = item.row.is_dir;
    let room = end.saturating_sub(LEFT + u16::from(slash));
    let ink = match on {
        true => look.ink.add_modifier(Modifier::BOLD),
        false => look.ink,
    };
    let gone = app.is_gone(&item.row.path);
    let mut x = LEFT;
    for (Glyph { text, .. }, hit) in text::name(&item.name, &item.hits, usize::from(room)) {
        let style = match hit {
            _ if gone => look.faint.add_modifier(Modifier::CROSSED_OUT),
            true => look.hit,
            false => ink,
        };
        x = page.put(x, y, end, &text, style);
    }
    if slash {
        page.put(x, y, end, "/", look.faint);
    }
}

/// Where the selected row is and its date, under it in a narrow terminal.
fn second_line(item: &Item, look: &Look, page: &mut Page, y: u16) {
    let end = page.w - 2;
    let date = item.modified();
    page.put_right(end, y, &date, look.muted);
    let end = end.saturating_sub(text::width(&date) as u16 + 2);
    let folder = text::folder(&item.folder, usize::from(end.saturating_sub(LEFT)));
    page.put(LEFT, y, end, &folder, look.muted);
}

/// What the selected file holds, right of the list.
fn preview(app: &App, pane: &Pane, look: &Look, page: &mut Page) {
    let edge = app.list_width();
    let last = page.h - 1;
    for y in 2..last {
        page.put(edge, y, page.w, "│", look.line);
    }
    let (left, end) = (edge + 2, page.w - 1);
    let room = usize::from(end - left);
    let item = Item::new(pane.row.clone(), &[]);
    let mut x = left;
    for (g, _) in text::name(&item.name, &[], room) {
        x = page.put(x, 2, end, &g.text, look.ink.add_modifier(Modifier::BOLD));
    }
    let size = match item.size.is_empty() {
        true => String::new(),
        false => item.size.clone() + "  ",
    };
    let x = page.put(left, 3, end, &size, look.faint);
    let folder = text::folder(&item.folder, usize::from(end - x));
    page.put(x, 3, end, &folder, look.faint);
    let trashed = app.is_gone(&pane.row.path);
    let trashed = trashed.then(|| Body::Says(format!("In the {TRASH}")));
    let (lines, numbered) = match trashed.as_ref().or(pane.body.as_ref()) {
        None => return,
        Some(Body::Says(why)) => {
            page.put(left, 5, end, &appcore::data::shown(why), look.muted);
            return;
        }
        Some(Body::Lines { lines, numbered }) => (lines, *numbered),
    };
    let from = match numbered {
        true => left + lines.len().to_string().len() as u16 + 2,
        false => left,
    };
    let room = usize::from(end.saturating_sub(from));
    for ((i, line), y) in app
        .preview_lines(lines, numbered)
        .skip(pane.top)
        .zip(5..last)
    {
        if numbered {
            page.put_right(from - 2, y, &(i + 1).to_string(), look.faint);
        }
        // Only as much of a line as can show is put in order.
        let cut: String = line.chars().take(room * 2).collect();
        let hits = appcore::data::hits(&cut, &app.words);
        // Each part of a line runs in the direction of the whole.
        let level = text::direction(&lines[i]);
        let rtl = level.is_rtl();
        let glyphs = text::visual(&cut, Some(level));
        // What reads from the right starts at the right, and is cut at the left.
        let wide: usize = glyphs.iter().map(Glyph::width).sum();
        let mut skip = if rtl { wide.saturating_sub(room) } else { 0 };
        let mut x = match rtl {
            true => (end - wide.min(room) as u16).max(from),
            false => from,
        };
        for g in &glyphs {
            if skip > 0 {
                skip = skip.saturating_sub(g.width());
                continue;
            }
            let hit = hits.iter().any(|(a, b)| (*a..*b).contains(&g.at.start));
            x = page.put(x, y, end, &g.text, if hit { look.hit } else { look.muted });
        }
    }
}

/// The open menu, over the bottom right of the list; where its caret stands.
fn menu(app: &App, look: &Look, page: &mut Page) -> Option<(u16, u16)> {
    let menu = app.menu.as_ref()?;
    let lines = app.menu_lines();
    // A line apart where another group starts, while nothing narrows them.
    let gap = |i: usize| i > 0 && menu.typed.is_empty() && lines[i].group != lines[i - 1].group;
    let mut rows: Vec<Option<usize>> = Vec::new();
    for i in 0..lines.len() {
        if gap(i) {
            rows.push(None);
        }
        rows.push(Some(i));
    }
    let h = (rows.len() as u16 + 3).min(page.h.saturating_sub(2)).max(4);
    let w = 48.min(page.w.saturating_sub(2));
    if w < 12 || page.h < h + 1 {
        return Some((0, 0));
    }
    let (left, top) = (page.w - w - 1, page.h - 1 - h);
    let (right, bottom) = (left + w, top + h - 1);
    for y in top..=bottom {
        page.clear(left, y, right);
    }
    let side = "─".repeat(usize::from(w) - 2);
    page.put(left, top, right, &format!("╭{side}╮"), look.line);
    page.put(left, bottom, right, &format!("╰{side}╯"), look.line);
    for y in top + 1..bottom {
        page.put(left, y, right, "│", look.line);
        page.put_right(right, y, "│", look.line);
    }
    let (from, end) = (left + 3, right - 2);
    page.put(left + 2, top + 1, end, "›", look.glass);
    let field = from + 1;
    let glyphs = text::visual(&menu.typed, Some(Level::ltr()));
    let caret = field + text::caret(&glyphs, menu.typed.len()) as u16;
    if menu.typed.is_empty() {
        let asks = fit_end(
            &appcore::data::shown(&menu.asks()),
            usize::from(end - field),
        );
        page.put(field, top + 1, end, &in_order(&asks), look.faint);
    }
    let mut x = field;
    for g in &glyphs {
        x = page.put(x, top + 1, end, &g.text, look.ink);
    }
    // Scrolled so that the marked line shows.
    let room = usize::from(bottom - top - 2);
    let at = rows.iter().position(|r| *r == Some(menu.at)).unwrap_or(0);
    let skip = (at + 1).saturating_sub(room);
    for (row, y) in rows.iter().skip(skip).zip(top + 2..bottom) {
        let Some(i) = row else {
            page.put(left + 1, y, right - 1, &side, look.line);
            continue;
        };
        let line = &lines[*i];
        let on = *i == menu.at;
        if on {
            page.fill_from(left + 1, right - 1, y, look.selected);
        }
        let name = appcore::data::shown(&line.name);
        let ends = if line.note.is_empty() {
            line.keys
        } else {
            &line.note
        };
        // The name goes before what is said of it.
        let left_over = usize::from(end - from).saturating_sub(text::width(&name) + 2);
        if left_over > 0 {
            page.put_right(end, y, &fit_end(ends, left_over), look.muted);
        }
        let ink = match line.on || on {
            true => look.ink.add_modifier(Modifier::BOLD),
            false => look.ink,
        };
        if line.on {
            page.put(left + 1, y, end, "•", look.accent);
        }
        page.put(from, y, end, &in_order(&name), ink);
    }
    if lines.is_empty() {
        page.put(from, top + 2, end, "Nothing like it here", look.muted);
    }
    Some((caret.min(end), top + 1))
}

/// What the history suggests, what was opened last, and the saved filters.
fn home(app: &App, look: &Look, page: &mut Page) {
    let lines = app.home_lines();
    if lines.is_empty() {
        let says = match app.line.text.is_empty() {
            true => "Type a part of a name. What you open is suggested here.",
            false => "No saved filter has this name.",
        };
        page.put(LEFT, LIST_TOP, page.w - 1, says, look.muted);
        return;
    }
    let at = columns(page.w, false);
    let why_from = page.w.saturating_sub(page.w / 3);
    let shown = lines.iter().skip(app.home_top(&lines)).take(app.lines());
    for (line, y) in shown.zip(LIST_TOP..page.h - 1) {
        let (i, entry) = match line {
            HomeLine::Gap => continue,
            HomeLine::Title(t) => {
                page.put(LEFT, y, page.w, t, look.faint);
                continue;
            }
            HomeLine::Entry(i, entry) => (*i, *entry),
        };
        let on = i == app.first.at;
        if on {
            mark_selected(look, page, y);
        }
        let quiet = if on { look.muted } else { look.faint };
        // The second column, up to where the reasons start if they show.
        let from = at.folder.map(|(from, _)| from);
        match entry {
            Home::Opened(i) => {
                let Some((item, why, _)) = app.suggested.get(i) else {
                    continue;
                };
                name(app, item, on, look, page, y, at.name);
                let Some(from) = from else { continue };
                let mut to = page.w - 2;
                if page.w >= 100 {
                    let why = fit_end(why, usize::from(to - why_from));
                    page.put_right(to, y, &why, quiet);
                    to = why_from - 2;
                }
                let folder = text::folder(&item.folder, usize::from(to.saturating_sub(from)));
                page.put(from, y, to, &folder, quiet);
            }
            Home::Saved(i) => {
                let saved = &app.first.saved[i];
                let shown = in_order(&appcore::data::shown(&saved.name));
                page.put(LEFT, y, at.name, &shown, look.ink);
                if let Some(from) = from {
                    let what = saved.described();
                    page.put(from, y, page.w - 2, &appcore::data::shown(&what), quiet);
                }
            }
        }
    }
}

/// `s` cut at its end to `cells`.
fn fit_end(s: &str, cells: usize) -> String {
    if text::width(s) <= cells {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        if text::width(&out) + 2 > cells {
            break;
        }
        out.push(c);
    }
    out.trim_end().to_string() + "…"
}

/// What the index knows, or what the last key came to; then the keys.
fn bottom(app: &App, look: &Look, page: &mut Page) {
    let y = page.h - 1;
    page.fill(y, look.band);
    let (dot, says) = match &app.index {
        Index::Opening => (look.busy, "opening the index".into()),
        Index::Reading(n) => (
            look.busy,
            format!("reading, {} so far", counted(*n, "name")),
        ),
        Index::Ready(asof) if page.w < WIDE => (look.live, asof.clone()),
        Index::Ready(asof) => (look.live, format!("{}, {asof}", app.places)),
        Index::Failed(why) => (look.danger, why.clone()),
    };
    page.put(1, y, 2, "●", dot);
    let (says, style) = match &app.notice {
        Some(n) => (&n.text, if n.bad { look.danger } else { look.ink }),
        None => (&says, look.muted),
    };
    let says = in_order(&fit_end(
        &appcore::data::shown(says),
        usize::from(page.w - 4),
    ));
    let x = page.put(LEFT, y, page.w - 1, &says, style) + 2;

    let open = if app.picks { "use this path" } else { "open" };
    let esc = match app.line.text.is_empty() && app.line.scope.is_none() {
        true => "quit",
        false => "clear",
    };
    let keys = [
        ("Enter", open),
        ("Alt+E", "edit"),
        ("Alt+C", "copy path"),
        ("Alt+G", "go there"),
        ("Ctrl+F", "filter"),
        ("Ctrl+K", "more"),
        ("Esc", esc),
    ];
    // The first that fit, and Esc before the rest: it is the way out.
    let width = |(key, does): &(&str, &str)| (key.len() + 1 + does.len() + 3) as u16;
    let mut room = (page.w + 2).saturating_sub(x);
    let mut shown = [false; 7];
    let going = if app.picks { None } else { Some(3) };
    for i in [0, 6, 5, 1, 2, 4].into_iter().chain(going) {
        if width(&keys[i]) > room {
            break;
        }
        room -= width(&keys[i]);
        shown[i] = true;
    }
    let mut x = x + room;
    for ((key, does), _) in keys.iter().zip(shown).filter(|(_, on)| *on) {
        x = page.put(x, y, page.w, key, look.ink.add_modifier(Modifier::BOLD)) + 1;
        x = page.put(x, y, page.w, does, look.muted) + 3;
    }
}

#[cfg(test)]
#[path = "draw_tests.rs"]
mod tests;
