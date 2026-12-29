//! The results table: which columns it shows, in what order and how wide, how high its rows are,
//! and what the person's changes make of it.
//!
//! The person sets widths; the window sets the room. `Table::solve` lays the one out in the
//! other and never writes to the table, so a window made narrow and wide again shows it as it
//! was. A drag is worked out from the layout and the widths at its press (`Layout::trade`).
//! Every width is a whole number of pixels, so sums are exact and text stays sharp.

use crate::store;
use crate::tokens as tk;
use engine::{AttrSet, SortBy};

/// A column of the results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    Folder,
    Size,
    Modified,
    Type,
    Extension,
    Created,
    Opened,
    Owner,
    Marks,
}

/// How a column takes its width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// It shares the room the others leave: Name and Folder.
    Flex,
    /// It has the width the person gave it.
    Fixed,
    /// Fixed, and with a short form that fits its `min`, for want of room.
    Date,
}

/// What does not change about a column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Facts {
    /// Its name in the preferences file.
    pub id: &'static str,
    pub title: &'static str,
    pub kind: Kind,
    pub min: f32,
    /// The room it needs to show at all (`Table::solve`); the width it starts at, but for Name
    /// and Folder (`START`).
    pub default: f32,
    pub max: f32,
    /// Whether it holds figures: right-aligned, in the mono face.
    pub figures: bool,
    /// The order of the results by it, and whether a first click on its title asks for it
    /// descending.
    pub sort: SortBy,
    pub descending: bool,
}

/// The widest Name and Folder are saved.
const WIDEST: f32 = 4000.0;

/// What Name can do with before another column drops: about 33 letters. Under its default it is
/// the last to give, after the dates have gone short.
pub const NAME_TIGHT: f32 = 220.0;

/// In the order of `Column`.
const FACTS: [Facts; Column::ALL.len()] = {
    use Kind::{Date, Fixed, Flex};
    [
        facts("name", "Name", Flex, [120.0, 320.0, WIDEST], SortBy::Name),
        facts(
            "folder",
            "Folder",
            Flex,
            [80.0, 130.0, WIDEST],
            SortBy::Path,
        ),
        figures("size", "Size", Fixed, [54.0, 60.0, 96.0], SortBy::Size),
        figures("modified", "Modified", Date, DATE, SortBy::Modified),
        facts("type", "Type", Fixed, [56.0, 100.0, 200.0], SortBy::Type),
        facts(
            "ext",
            "Extension",
            Fixed,
            [72.0, 76.0, 100.0],
            SortBy::Extension,
        ),
        figures("created", "Created", Date, DATE, SortBy::Created),
        // Its title is the longest of the dates'.
        figures(
            "opened",
            "Last opened",
            Date,
            [84.0, DATE[1], DATE[2]],
            SortBy::Accessed,
        ),
        facts("owner", "Owner", Fixed, [52.0, 84.0, 200.0], SortBy::Owner),
        Facts {
            // Marked entries first: the others have nothing to show.
            descending: true,
            ..facts("marks", "Marks", Fixed, [50.0, 92.0, 160.0], SortBy::Marks)
        },
    ]
};

/// The widths of a date: "14 Nov 2023", "Yesterday 09:14", and as far as it can be dragged.
const DATE: [f32; 3] = [80.0, 112.0, 144.0];

/// A column of words, which sorts from A.
const fn facts(
    id: &'static str,
    title: &'static str,
    kind: Kind,
    [min, default, max]: [f32; 3],
    sort: SortBy,
) -> Facts {
    Facts {
        id,
        title,
        kind,
        min,
        default,
        max,
        figures: false,
        sort,
        descending: false,
    }
}

/// A column of figures, which sorts from the largest or the newest.
const fn figures(
    id: &'static str,
    title: &'static str,
    kind: Kind,
    widths: [f32; 3],
    sort: SortBy,
) -> Facts {
    Facts {
        figures: true,
        descending: true,
        ..facts(id, title, kind, widths, sort)
    }
}

impl Column {
    pub const ALL: [Column; 10] = [
        Column::Name,
        Column::Folder,
        Column::Size,
        Column::Modified,
        Column::Type,
        Column::Extension,
        Column::Created,
        Column::Opened,
        Column::Owner,
        Column::Marks,
    ];

    pub const fn facts(self) -> &'static Facts {
        &FACTS[self as usize]
    }

    fn of_id(id: &str) -> Option<Column> {
        Column::ALL.into_iter().find(|c| c.facts().id == id)
    }

    /// `w` as a width the person may give it.
    fn width(self, w: f32) -> f32 {
        w.round().clamp(self.facts().min, self.facts().max)
    }
}

/// The width the person gave each column, shown or not, by `Column as usize`.
pub type Widths = [f32; Column::ALL.len()];

/// The widths a table starts with.
const START: Widths = {
    let mut widths = [0.0; Column::ALL.len()];
    let mut i = 0;
    while i < widths.len() {
        widths[i] = FACTS[i].default;
        i += 1;
    }
    // Name and Folder need less than they start with, so that the other columns stay longer.
    widths[Column::Name as usize] = 420.0;
    widths[Column::Folder as usize] = 280.0;
    widths
};

/// What each window, the full one and the summon window, has of its own: the two differ in
/// size, so a drag in one must not spoil the other.
#[derive(Debug, Clone, PartialEq)]
pub struct Pane {
    pub widths: Widths,
    /// Whether the header row shows.
    pub header: bool,
}

/// The results table, as the person set it up.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    /// The columns ticked, in order, Name always first.
    pub columns: Vec<Column>,
    /// The height of a row (`row_height`), with a mouse.
    pub row: f32,
    /// Whether a touch screen's rows are `tk::TOUCH_ROW_MORE` higher, for photos. No height in
    /// `row`: a finger needs more than most of a mouse's heights, and one preferences file may
    /// serve both, where the choice made for one must not spoil the other's.
    pub large: bool,
    pub full: Pane,
    pub summon: Pane,
}

/// A new table's columns.
const AT_FIRST: [Column; 4] = [Column::Name, Column::Folder, Column::Size, Column::Modified];

/// How many columns a phone's row has under its name, at the most.
const UNDER: usize = 3;

impl Default for Table {
    /// A table nobody has changed yet.
    fn default() -> Table {
        let pane = Pane {
            widths: START,
            header: true,
        };
        Table {
            columns: AT_FIRST.to_vec(),
            row: tk::ROW,
            large: false,
            full: pane.clone(),
            summon: pane,
        }
    }
}

/// `h` as the height of a row: from 24 px, which a line of text needs, to 72, and whole, so
/// that rows millions down are still placed exactly.
pub fn row_height(h: f32) -> f32 {
    h.round().clamp(ROW_LEAST, 72.0)
}

/// The lowest a row goes.
pub const ROW_LEAST: f32 = 24.0;

/// How wide the place at the start of a row `high` is, for its icon: from `tk::ROW_TALL` a square
/// as high as the row allows, which a photo's own picture fills.
pub fn lead(high: f32) -> f32 {
    if high < tk::ROW_TALL {
        tk::ICON
    } else {
        high - 2.0 * tk::SPACE_SM
    }
}

/// The heights a menu offers for the rows, each by its name. A row's edge can be dragged to any
/// other (`row_height`).
pub const ROW_HEIGHTS: [(&str, f32); 5] = [
    ("Compact", ROW_LEAST),
    ("Normal", tk::ROW),
    ("Roomy", 36.0),
    ("Tall", tk::ROW_TALL),
    ("Large", 56.0),
];

/// `h` as the height of a row whose edge is dragged: that of a menu's entry within 2 px of it.
pub fn dragged_height(h: f32) -> f32 {
    let h = row_height(h);
    let near = ROW_HEIGHTS.iter().find(|(_, of)| (h - of).abs() <= 2.0);
    near.map_or(h, |&(_, of)| of)
}

/// One cell of a row, or one title of the header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub column: Column,
    /// Where it starts, from the start of the first cell.
    pub x: f32,
    pub w: f32,
    /// The bounds a drag keeps `w` in. Both are the short form's width for a date that is short
    /// for want of room.
    pub min: f32,
    pub max: f32,
}

/// The table laid out in a window: the same for the header and every row.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// What shows, left to right; the cells and the gaps between them fill the room exactly.
    pub cells: Vec<Cell>,
    /// The ticked columns that the index has and the room has not.
    pub dropped: Vec<Column>,
    /// Whether every date shows in its short form for want of room.
    pub short_dates: bool,
    /// How many pixels one of the table's is: more than one where text is larger than the 12 px
    /// that the widths here were measured with (`scaled`).
    pub unit: f32,
}

impl Layout {
    pub fn shows(&self, column: Column) -> bool {
        self.cells.iter().any(|c| c.column == column)
    }

    /// Whether the date in `cell` is in its short form: for want of room, or because the person
    /// made its column too narrow for the long one.
    pub fn short(&self, cell: &Cell) -> bool {
        self.short_dates || cell.w < cell.column.facts().default * self.unit
    }

    /// The layout to draw where text is `unit` times 12 px: solved for as much less room,
    /// with every width as much wider, a column holds the same words whatever their size.
    pub fn scaled(mut self, unit: f32) -> Layout {
        if unit != 1.0 {
            for c in &mut self.cells {
                for w in [&mut c.x, &mut c.w, &mut c.min, &mut c.max] {
                    *w *= unit;
                }
            }
            self.unit *= unit;
        }
        self
    }
}

/// The gap between two cells: wider where figures, which end at their cell's right edge, meet
/// words that start at their cell's left one.
fn gap(left: Column, right: Column) -> f32 {
    if left.facts().figures && !right.facts().figures {
        24.0
    } else {
        12.0
    }
}

/// The room `columns` need to show side by side, or, `tight`, can do with: their dates in the
/// short form and Name at `NAME_TIGHT`.
fn need(columns: &[Column], tight: bool) -> f32 {
    let gaps: f32 = columns.windows(2).map(|p| gap(p[0], p[1])).sum();
    let cells = columns.iter().map(|&c| match c.facts() {
        _ if tight && c == Column::Name => NAME_TIGHT,
        f if tight && f.kind == Kind::Date => f.min,
        f => f.default,
    });
    gaps + cells.sum::<f32>()
}

/// Whether an index that keeps the optional attributes `kept` has what `column` shows.
fn indexed(column: Column, kept: AttrSet) -> bool {
    kept.contains(column.facts().sort.needs())
}

/// What a table is laid out for.
#[derive(Debug, Clone, Copy)]
pub struct Fitting {
    /// A row's inner width less its icon and the gap after it.
    pub room: f32,
    /// The column the results are ordered by.
    pub sorted: Column,
    /// The optional attributes the index keeps: a column of another is left out.
    pub kept: AttrSet,
    /// Whether it is for a phone's rows, which are no lines of columns: they have a few of them
    /// under the name (`Table::under`) and one at their right end (`end`).
    pub phone: bool,
}

impl Fitting {
    /// Whether the index has what `column` shows.
    pub fn has(&self, column: Column) -> bool {
        indexed(column, self.kept)
    }

    /// What stands at the right end of a phone's row, ticked or not: what the results are ordered
    /// by, which says why the rows are in the order they are. The name and the folder have their
    /// places at the row's start: for them it is the date.
    pub fn end(&self) -> Option<Column> {
        let named = matches!(self.sorted, Column::Name | Column::Folder);
        let end = if named || !self.has(self.sorted) {
            Column::Modified
        } else {
            self.sorted
        };
        self.phone.then_some(end)
    }
}

impl Table {
    /// The columns that show in `room`, and whether their dates are short. Neither depends on a
    /// width the person set, so no column comes or goes while one is dragged.
    ///
    /// Dates go short first, all at once, and stay so while anything is dropped: a date changes
    /// its form once as a window narrows. Name gives next, down to `NAME_TIGHT`. Then the last
    /// column goes, and so on, but not Name, nor the sorted one, which says why the rows are in
    /// the order they are.
    ///
    /// On a phone: Name and the first `UNDER` after it but the one at the rows' right end.
    fn showing(&self, to: &Fitting) -> (Vec<Column>, bool) {
        let room = to.room.floor();
        let mut shown = self.columns.clone();
        shown.retain(|&c| to.has(c));
        if to.phone {
            shown.retain(|&c| Some(c) != to.end());
            shown.truncate(1 + UNDER);
            return (shown, true);
        }
        let tight = need(&shown, false) > room;
        while need(&shown, tight) > room {
            let last = shown
                .iter()
                .rposition(|&c| c != Column::Name && c != to.sorted);
            let Some(last) = last else {
                // Beside the sorted column alone, Name may go down to its `min`.
                if need(&shown, tight) - (NAME_TIGHT - Column::Name.facts().min) > room {
                    shown.truncate(1);
                }
                break;
            };
            shown.remove(last);
        }
        (shown, tight)
    }

    /// Lay the table out: `widths` are the window's (`Pane::widths`).
    pub fn solve(&self, widths: &Widths, to: &Fitting) -> Layout {
        let room = to.room.floor().max(0.0);
        let (shown, short_dates) = self.showing(to);
        let dropped = self.columns.iter().copied();
        let dropped = dropped
            .filter(|&c| to.has(c) && !shown.contains(&c) && Some(c) != to.end())
            .collect();
        let mut cells: Vec<Cell> = shown
            .iter()
            .map(|&column| {
                let f = column.facts();
                let (min, max) = match f.kind {
                    // Name alone takes the room, whatever it is.
                    Kind::Flex if shown.len() == 1 => (0.0, room),
                    Kind::Flex => (f.min, f32::INFINITY),
                    Kind::Date if short_dates => (f.min, f.min),
                    Kind::Fixed | Kind::Date => (f.min, f.max),
                };
                let w = widths[column as usize].round().clamp(min, max);
                Cell {
                    column,
                    x: 0.0,
                    w,
                    min,
                    max,
                }
            })
            .collect();
        share(&mut cells, room);
        let mut x = 0.0;
        for i in 0..cells.len() {
            if i > 0 {
                x += gap(cells[i - 1].column, cells[i].column);
            }
            cells[i].x = x;
            x += cells[i].w;
        }
        Layout {
            cells,
            dropped,
            short_dates,
            unit: 1.0,
        }
    }

    /// The columns under the name in a phone's rows, in order.
    pub fn under(&self, to: &Fitting) -> Vec<Column> {
        let (mut shown, _) = self.showing(to);
        shown.remove(0);
        shown
    }

    /// The room in which a row's content has plenty, with the optional attributes `kept` in the
    /// index: a preview beside the list takes what the window has past it, until the person gives
    /// it a width. What the columns need past those of a new table comes on top of
    /// `tk::CONTENT_MAX`, so that beside a preview too they take nothing from the others.
    pub fn plenty(&self, kept: AttrSet) -> f32 {
        let columns = self.columns.iter().copied();
        let columns: Vec<Column> = columns.filter(|&c| indexed(c, kept)).collect();
        let more = need(&columns, false) - need(&AT_FIRST, false);
        tk::CONTENT_MAX + more.max(0.0)
    }

    /// Show `column`, or hide it. It comes last, or, where the room would drop it there, as far
    /// right as it does show, so that what was just ticked is seen; another column may drop for
    /// it. Name stays.
    pub fn toggle(&mut self, column: Column, to: &Fitting) {
        if let Some(at) = self.columns.iter().position(|&c| c == column) {
            if column != Column::Name {
                self.columns.remove(at);
            }
            return;
        }
        if !self.seat(column, self.columns.len(), to) {
            // No room for it anywhere, or not in the index yet.
            self.columns.push(column);
        }
    }

    /// Put `column`, not in the table, at `at`, or as far right before it as the room shows it.
    /// Whether it shows anywhere; it is not put in if not.
    fn seat(&mut self, column: Column, at: usize, to: &Fitting) -> bool {
        (1..=at).rev().any(|seat| {
            self.columns.insert(seat, column);
            let shows = self.showing(to).0.contains(&column);
            if !shows {
                self.columns.remove(seat);
            }
            shows
        })
    }

    /// Put `column`, one that shows, right before `next`, another, or, with none, after the last
    /// that shows; a little further left, or back where it was, where the wider gaps of the new
    /// order would drop it. Nothing goes before Name, and Name does not move.
    pub fn move_before(&mut self, column: Column, next: Option<Column>, to: &Fitting) {
        if column == Column::Name || next == Some(column) || !self.columns.contains(&column) {
            return;
        }
        let was = self.columns.clone();
        let (shown, _) = self.showing(to);
        self.columns.retain(|&c| c != column);
        let place = |of: Column| self.columns.iter().position(|&c| c == of);
        let at = match next {
            Some(next) => place(next),
            // Past the dropped ones it would be dropped itself.
            None => shown.into_iter().rev().find_map(place).map(|last| last + 1),
        };
        if !self.seat(column, at.unwrap_or(self.columns.len()).max(1), to) {
            self.columns = was;
        }
    }

    /// Move `column` `by` places to the right (left when negative) among the columns that show,
    /// so that every step is seen. On a phone, whose rows have room for few, a step left takes one
    /// that is dropped to the last place that shows.
    pub fn move_by(&mut self, column: Column, by: isize, to: &Fitting) {
        let (shown, _) = self.showing(to);
        let Some(from) = shown.iter().position(|&c| c == column) else {
            if to.phone && by < 0 {
                self.move_before(column, shown.last().copied(), to);
            }
            return;
        };
        let last = shown.len() - 1;
        let at = from.saturating_add_signed(by).clamp(1.min(last), last);
        let next = if at < from { at } else { at + 1 };
        if at != from {
            self.move_before(column, shown.get(next).copied(), to);
        }
    }

    /// The table as the preferences say (`store::Prefs`): `said` gives the value of a key.
    /// What is missing, empty or makes no sense is as in a new table, and an id this version does
    /// not know is skipped, so a file from another version, or changed by hand, is read as far as
    /// it can be.
    pub fn parse<'a>(said: impl Fn(&str) -> Option<&'a str>) -> Table {
        let said = |key| said(key).filter(|v| !v.is_empty());
        let mut table = Table::default();
        let mut columns = Vec::new();
        for id in said(store::PREF_TABLE_COLUMNS).unwrap_or("").split(',') {
            match Column::of_id(id.trim()) {
                Some(c) if !columns.contains(&c) => columns.push(c),
                _ => {}
            }
        }
        if !columns.is_empty() {
            columns.retain(|&c| c != Column::Name);
            columns.insert(0, Column::Name);
            table.columns = columns;
        }
        let number = |v: &str| v.trim().parse().ok().filter(|n: &f32| n.is_finite());
        for (key, pane) in [
            (store::PREF_TABLE_WIDTHS, &mut table.full),
            (store::PREF_TABLE_WIDTHS_SUMMON, &mut table.summon),
        ] {
            for entry in said(key).unwrap_or("").split(',') {
                let Some((id, w)) = entry.split_once(':') else {
                    continue;
                };
                if let (Some(c), Some(w)) = (Column::of_id(id.trim()), number(w)) {
                    pane.widths[c as usize] = c.width(w);
                }
            }
        }
        if let Some(h) = said(store::PREF_TABLE_ROW).and_then(number) {
            table.row = row_height(h);
        }
        table.large = said(store::PREF_TABLE_TOUCH_ROW).is_some_and(|v| v.trim() == LARGE);
        if let Some(on) = said(store::PREF_TABLE_HEADER) {
            let on = |window| on.split(',').any(|w| w.trim() == window);
            if on(FULL) || on(SUMMON) || on(NEITHER) {
                table.full.header = on(FULL);
                table.summon.header = on(SUMMON);
            }
        }
        table
    }

    /// The preferences that say this table, each key with its value (`parse`).
    pub fn format(&self) -> [(&'static str, String); 6] {
        let ids: Vec<&str> = self.columns.iter().map(|c| c.facts().id).collect();
        let widths = |pane: &Pane| {
            let each = Column::ALL.map(|c| format!("{}:{}", c.facts().id, pane.widths[c as usize]));
            each.join(",")
        };
        let header = match (self.full.header, self.summon.header) {
            (true, true) => format!("{FULL},{SUMMON}"),
            (true, false) => FULL.to_string(),
            (false, true) => SUMMON.to_string(),
            // Said in a word: an empty value is the default, as for every preference.
            (false, false) => NEITHER.to_string(),
        };
        let touch_row = if self.large { LARGE } else { NORMAL };
        [
            (store::PREF_TABLE_COLUMNS, ids.join(",")),
            (store::PREF_TABLE_WIDTHS, widths(&self.full)),
            (store::PREF_TABLE_WIDTHS_SUMMON, widths(&self.summon)),
            (store::PREF_TABLE_ROW, self.row.to_string()),
            (store::PREF_TABLE_TOUCH_ROW, touch_row.to_string()),
            (store::PREF_TABLE_HEADER, header),
        ]
    }
}

/// The two windows, as `store::PREF_TABLE_HEADER` names them, and what it says for neither.
const FULL: &str = "full";
const SUMMON: &str = "summon";
const NEITHER: &str = "none";

/// What `store::PREF_TABLE_TOUCH_ROW` says of `Table::large`.
const NORMAL: &str = "normal";
const LARGE: &str = "large";

/// Give `cells`, each as wide as the person made it, the widths that fill `room`. Fixed ones
/// keep theirs, but give back what they have over their default where Name and Folder would
/// go under `keep`. The rest is Name's and Folder's, in proportion to their widths.
fn share(cells: &mut [Cell], room: f32) {
    let flex = |c: &Cell| c.column.facts().kind == Kind::Flex;
    let gaps: f32 = cells
        .windows(2)
        .map(|p| gap(p[0].column, p[1].column))
        .sum();
    let least: f32 = cells
        .iter()
        .map(|c| if flex(c) { keep(c) } else { c.w })
        .sum();
    let mut over = least + gaps - room;
    for c in cells.iter_mut().rev().filter(|c| !flex(c)) {
        let back = over.min(c.w - c.column.facts().default).max(0.0);
        c.w -= back;
        over -= back;
    }
    let fixed: f32 = cells.iter().filter(|c| !flex(c)).map(|c| c.w).sum();
    let left = room - gaps - fixed;
    let folder = cells.iter().position(|c| c.column == Column::Folder);
    let name = folder.map_or(left, |f| {
        let (name, folder) = (&cells[0], &cells[f]);
        let most = left - keep(folder);
        let part = (left * name.w / (name.w + folder.w)).round();
        part.max(keep(name)).min(most)
    });
    if let Some(f) = folder {
        cells[f].w = left - name;
    }
    if let Some(first) = cells.first_mut() {
        first.w = name;
    }
}

/// What Name and Folder are left with when others want room: their default, or less where the
/// person made them so.
fn keep(c: &Cell) -> f32 {
    c.w.min(c.column.facts().default)
}

impl Layout {
    /// The window's widths with the divider after cell `i` dragged `dx` pixels to the right
    /// (left when negative). `self` and `widths` are those at the press, and `dx` is the way
    /// from there, so a drag back to where it began restores the table as it was.
    ///
    /// The divider follows the pointer: the cell on the side that grows takes what the ones on
    /// the other side give, the nearest first, each down to its `min`, and the divider stops
    /// where that cell is at its `max` or the others have no more. What the window then shows is
    /// what it keeps: every cell's width as laid out, not only those that changed.
    pub fn trade(&self, widths: &Widths, i: usize, dx: f32) -> Widths {
        let mut cells = self.cells.clone();
        shift(&mut cells, i, dx.round());
        self.written(widths, &cells)
    }

    /// The window's widths with `column` as wide as `natural`, its widest value on screen, or
    /// as near as it gets without Name or Folder going under their `keep` for more than its
    /// default.
    pub fn fit(&self, widths: &Widths, column: Column, natural: f32) -> Widths {
        self.resize(widths, column, |_| natural.ceil(), keep)
    }

    /// The window's widths with `column` a step wider, or narrower.
    pub fn nudge(&self, widths: &Widths, column: Column, wider: bool) -> Widths {
        // One laid out under its width for want of room gets no wider by asking for less.
        let least = match column.facts().kind {
            Kind::Fixed | Kind::Date if wider => widths[column as usize],
            _ => 0.0,
        };
        let by = if wider { 24.0 } else { -24.0 };
        self.resize(widths, column, |w| (w + by).max(least), |c| c.min)
    }

    /// The window's widths with `column` as wide as `to` makes of its width, within its bounds.
    /// No divider is dragged here, so what it takes or gives is Name's and Folder's, then what
    /// other columns have over their default (`share`): the layout sees to that for a column that
    /// is not one of the two, and those trade with each other, the other left its `least`.
    fn resize(
        &self,
        widths: &Widths,
        column: Column,
        to: impl Fn(f32) -> f32,
        least: impl Fn(&Cell) -> f32,
    ) -> Widths {
        let mut cells = self.cells.clone();
        let of = |column| self.cells.iter().position(|c| c.column == column);
        let Some(at) = of(column).filter(|&i| cells[i].min < cells[i].max) else {
            return *widths;
        };
        let was = cells[at].w;
        let w = to(was).round().clamp(cells[at].min, cells[at].max);
        let other = match column {
            Column::Name => of(Column::Folder),
            Column::Folder => of(Column::Name),
            _ => {
                let mut new = *widths;
                new[column as usize] = w;
                return new;
            }
        };
        if let Some(other) = other {
            let both = was + cells[other].w;
            // What it holds already it need not give back.
            cells[at].w = w.min((both - least(&cells[other])).max(was));
            cells[other].w = both - cells[at].w;
        }
        self.written(widths, &cells)
    }

    /// `widths` once this layout's cells are as wide as `cells`: as they were if nothing moved.
    fn written(&self, widths: &Widths, cells: &[Cell]) -> Widths {
        let mut new = *widths;
        if cells == self.cells {
            return new;
        }
        for c in cells {
            // A date that is short only for want of room keeps its width for when there is some.
            if c.min < c.max {
                new[c.column as usize] = c.w;
            }
        }
        // A Folder that does not show keeps its size beside Name's.
        if cells.iter().all(|c| c.column != Column::Folder) {
            let (name, folder) = (Column::Name as usize, Column::Folder as usize);
            new[folder] = Column::Folder.width(widths[folder] * new[name] / widths[name]);
        }
        new
    }
}

/// Move the divider after cell `i` by `dx`, as far as the cell that grows has room under its
/// `max` and the others have some over their `min`.
fn shift(cells: &mut [Cell], i: usize, dx: f32) {
    if i + 1 >= cells.len() {
        return;
    }
    let right = dx > 0.0;
    let (grows, givers) = if right {
        (i, cells.len() - i - 1)
    } else {
        (i + 1, i + 1)
    };
    let want = dx.abs().min(cells[grows].max - cells[grows].w);
    let mut got = 0.0;
    for k in 0..givers {
        let c = &mut cells[if right { i + 1 + k } else { i - k }];
        let gives = (c.w - c.min).min(want - got);
        c.w -= gives;
        got += gives;
    }
    cells[grows].w += got;
}

#[cfg(test)]
mod tests {
    use super::Column::*;
    use super::*;
    use proptest::prelude::*;

    /// A table in a window: any columns in any order and any widths, sorted by any column.
    #[derive(Debug, Clone)]
    struct Case {
        table: Table,
        sorted: Column,
        room: f32,
    }

    #[test]
    fn a_menu_s_heights_are_ones_a_row_may_have_and_a_new_table_s_is_among_them() {
        let heights = ROW_HEIGHTS.map(|(_, h)| h);
        assert_eq!(heights.map(row_height), heights);
        assert!(heights.is_sorted());
        assert!(heights.contains(&Table::default().row));
    }

    #[test]
    fn a_dragged_edge_sticks_to_the_heights_the_menu_has() {
        let made = |h: f32| dragged_height(h);
        for (_, h) in ROW_HEIGHTS {
            for by in [-2.0, -1.0, 0.0, 1.0, 1.9] {
                // 26 px is as near to one as to the other.
                let to = if h + by == 26.0 { 24.0 } else { h };
                assert_eq!(made(h + by), to, "{h} {by:+}");
            }
        }
        for h in [32.0, 40.0, 50.0, 72.0] {
            assert_eq!(made(h), h);
        }
        assert_eq!(made(40.4), 40.0, "whole pixels");
        assert_eq!((made(-90.0), made(900.0)), (24.0, 72.0));
    }

    /// What an index keeps that keeps what every column shows.
    fn every() -> AttrSet {
        let needs = Column::ALL.map(|c| c.facts().sort.needs());
        needs.into_iter().fold(AttrSet::EMPTY, AttrSet::union)
    }

    /// Such an index, in `room`.
    fn in_room(room: f32, sorted: Column) -> Fitting {
        Fitting {
            room,
            sorted,
            kept: every(),
            phone: false,
        }
    }

    /// A phone whose results are ordered by `sorted`.
    fn phone(sorted: Column) -> Fitting {
        Fitting {
            phone: true,
            ..in_room(300.0, sorted)
        }
    }

    impl Case {
        fn at(&self, widths: &Widths, room: f32) -> Layout {
            self.table.solve(widths, &in_room(room, self.sorted))
        }

        fn layout(&self) -> Layout {
            self.at(&self.table.full.widths, self.room)
        }
    }

    fn cases() -> impl Strategy<Value = Case> {
        let others = Just(Column::ALL[1..].to_vec()).prop_shuffle();
        // How far each width is between its column's bounds, Name's and Folder's up to 900.
        let widths = prop::array::uniform10(0.0..=1.0f32);
        let sorted = prop::sample::select(Column::ALL.to_vec());
        (others, 0..=9usize, widths, sorted, 0.0..1500.0f32).prop_map(
            |(mut columns, shown, far, sorted, room)| {
                columns.truncate(shown);
                columns.insert(0, Name);
                let mut table = Table {
                    columns,
                    ..Table::default()
                };
                for c in Column::ALL {
                    let f = c.facts();
                    let w = f.min + far[c as usize] * (f.max.min(900.0) - f.min);
                    table.full.widths[c as usize] = w;
                }
                Case {
                    table,
                    sorted,
                    room,
                }
            },
        )
    }

    /// `table` saved and read.
    fn again(table: &Table) -> Table {
        let said = table.format();
        Table::parse(|key| said.iter().find(|(k, _)| *k == key).map(|(_, v)| &**v))
    }

    fn columns(l: &Layout) -> Vec<Column> {
        l.cells.iter().map(|c| c.column).collect()
    }

    /// What `solve` must lay out from the widths a change to `before` gave: the same columns,
    /// and each cell as wide as the change made it.
    fn holds(case: &Case, before: &Layout, widths: &Widths) -> Result<Layout, TestCaseError> {
        let after = case.at(widths, case.room);
        prop_assert_eq!(columns(&after), columns(before));
        prop_assert_eq!(after.short_dates, before.short_dates);
        if widths != &case.table.full.widths {
            for c in after.cells.iter().filter(|c| c.min < c.max) {
                prop_assert_eq!(c.w, widths[c.column as usize], "{:?}", c.column);
            }
        }
        Ok(after)
    }

    #[test]
    fn a_table_of_more_columns_has_plenty_with_as_much_more_as_they_need() {
        let mut table = Table::default();
        assert_eq!(table.plenty(every()), tk::CONTENT_MAX);
        table.columns.push(Type);
        assert_eq!(table.plenty(every()), tk::CONTENT_MAX + 24.0 + 100.0);
        table.columns.push(Extension);
        assert_eq!(table.plenty(every()), tk::CONTENT_MAX + 124.0 + 12.0 + 76.0);
        table.columns.truncate(2);
        assert_eq!(table.plenty(every()), tk::CONTENT_MAX, "never narrower");
        // A column the index lacks does not show, and needs no room.
        let mut table = Table::default();
        table.columns.push(Owner);
        assert!(table.plenty(every()) > tk::CONTENT_MAX);
        assert_eq!(table.plenty(AttrSet::EMPTY), tk::CONTENT_MAX);
    }

    proptest! {
        #![proptest_config(testkit::config(2000))]

        #[test]
        fn cells_and_gaps_fill_the_room_exactly(case in cases()) {
            let mut end = 0.0;
            for (i, c) in case.layout().cells.iter().enumerate() {
                if i > 0 {
                    let gap = c.x - end;
                    prop_assert!(gap == 12.0 || gap == 24.0, "{} before {:?}", gap, c.column);
                }
                prop_assert_eq!(c.w.fract(), 0.0);
                end = c.x + c.w;
            }
            prop_assert_eq!(end, case.room.floor());
        }

        #[test]
        fn cells_stand_in_the_tables_order(case in cases()) {
            let l = case.layout();
            let mut rest = case.table.columns.clone();
            rest.retain(|c| !l.dropped.contains(c));
            prop_assert_eq!(columns(&l), rest);
            prop_assert_eq!(l.cells[0].column, Name);
        }

        #[test]
        fn every_cell_is_within_its_bounds(case in cases()) {
            let l = case.layout();
            for c in &l.cells {
                prop_assert!(c.min <= c.w && c.w <= c.max, "{:?}", c);
                let f = c.column.facts();
                prop_assert!(l.cells.len() == 1 || (f.min <= c.w && c.min == f.min), "{:?}", c);
            }
        }

        #[test]
        fn the_sorted_column_shows_wherever_it_fits_beside_the_least_name(case in cases()) {
            let f = case.sorted.facts();
            let its = if f.kind == Kind::Date { f.min } else { f.default };
            let fits = 120.0 + 12.0 + its <= case.room;
            if fits && case.table.columns.contains(&case.sorted) {
                prop_assert!(columns(&case.layout()).contains(&case.sorted));
            }
        }

        #[test]
        fn a_drag_lays_out_as_it_was_drawn(
            case in cases(),
            i in 0..9usize,
            dx in -500.0..500.0f32,
        ) {
            let l = case.layout();
            let widths = &case.table.full.widths;
            let i = i % l.cells.len();
            let after = holds(&case, &l, &l.trade(widths, i, dx))?;
            // The divider went the pointer's way, no further, and what is on the side that
            // grows, past the cell beside it, stayed as it was.
            let edge = |l: &Layout| l.cells[i].x + l.cells[i].w;
            let went = edge(&after) - edge(&l);
            prop_assert!(went * dx >= 0.0 && went.abs() <= dx.abs().round(), "{}", went);
            let (left, right) = after.cells.split_at(i + 1);
            let still = if dx > 0.0 { 0..i } else { l.cells.len().min(i + 2)..l.cells.len() };
            prop_assert_eq!(&after.cells[still.clone()], &l.cells[still]);
            // Short of a stop, it is under the pointer.
            if let (Some(before), Some(next)) = (left.last(), right.first()) {
                let (grows, gives) = if dx > 0.0 { (before, right) } else { (next, left) };
                if grows.w < grows.max && gives.iter().any(|c| c.w > c.min) {
                    prop_assert_eq!(went, dx.round());
                }
            }
            prop_assert_eq!(l.trade(widths, i, 0.0), *widths);
        }

        #[test]
        fn more_room_never_drops_a_column(case in cases(), more in 0.0..300.0f32) {
            let wider = columns(&case.at(&case.table.full.widths, case.room + more));
            for c in columns(&case.layout()) {
                prop_assert!(wider.contains(&c), "{:?}", c);
            }
        }

        /// A window closed and opened shows what was dragged.
        #[test]
        fn a_drag_outlives_a_restart(
            case in cases(),
            (i, dx) in (0..9usize, -500.0..500.0f32),
        ) {
            let mut case = case;
            case.table.full.widths = case.layout().trade(&case.table.full.widths, i, dx);
            let before = case.layout();
            case.table = again(&case.table);
            prop_assert_eq!(case.layout(), before);
        }

        /// Fit and nudge give one column the width asked for, as far as the others can take or
        /// give it. Another fixed one gives only what it has over its default, and wider never
        /// leaves a column narrower than it was in a window with room for all.
        #[test]
        fn fitting_and_nudging_change_one_column_and_name_and_folder(
            case in cases(),
            which in 0..9usize,
            natural in 0.0..800.0f32,
            wider: bool,
        ) {
            let l = case.layout();
            let widths = &case.table.full.widths;
            let cell = l.cells[which % l.cells.len()];
            let step = if wider { 24.0 } else { -24.0 };
            let flex = |c: &Cell| c.column.facts().kind == Kind::Flex;
            for (new, to, fits) in [
                (l.fit(widths, cell.column, natural), natural.ceil(), true),
                (l.nudge(widths, cell.column, wider), cell.w + step, false),
            ] {
                let after = case.at(&new, case.room);
                prop_assert_eq!(columns(&after), columns(&l));
                let to = to.clamp(cell.min, cell.max);
                for (was, is) in l.cells.iter().zip(&after.cells) {
                    if is.column == cell.column {
                        // On its way there, or there.
                        let way = was.w.min(to)..=was.w.max(to);
                        prop_assert!(way.contains(&is.w), "{:?} to {}", was, to);
                    } else if flex(is) {
                        let least = if fits {
                            is.column.facts().default.min(widths[is.column as usize].floor())
                        } else {
                            is.min
                        };
                        // Up to its default a column has a right to the room.
                        let due = (cell.column.facts().default - cell.w).max(0.0);
                        prop_assert!(is.w + due >= was.w.min(least), "{:?} from {:?}", is, was);
                    } else if flex(&cell) {
                        prop_assert_eq!(is.w, was.w);
                    } else {
                        prop_assert!(is.w >= was.w.min(is.column.facts().default));
                    }
                }
                if wider && !fits && !flex(&cell) {
                    let c = cell.column as usize;
                    prop_assert!(new[c] >= widths[c].floor(), "{} from {}", new[c], widths[c]);
                }
            }
        }

        /// What was just ticked shows wherever Name, it and the sorted column have room.
        #[test]
        fn a_column_ticked_shows(
            case in cases(),
            column in prop::sample::select(Column::ALL[1..].to_vec()),
        ) {
            let Case { mut table, sorted, room } = case.clone();
            let to = in_room(room, sorted);
            table.columns.retain(|&c| c != column);
            let without = table.columns.clone();
            table.toggle(column, &to);
            let at = table.columns.iter().position(|&c| c == column).unwrap();
            let shows = |t: &Table| t.showing(&to).0.contains(&column);
            let mut least = vec![Name, column];
            if sorted != Name && sorted != column && without.contains(&sorted) {
                least.push(sorted);
            }
            prop_assert!(shows(&table) || need(&least, true) > room);
            // One place further right it would not, or there is none.
            if at < without.len() {
                let mut right = table.clone();
                right.columns.swap(at, at + 1);
                prop_assert!(shows(&table) && !shows(&right));
            }
            table.toggle(column, &to);
            prop_assert_eq!(table.columns, without);
        }

        /// A column that shows still does wherever it is moved, and the others keep their order.
        #[test]
        fn a_column_moved_still_shows(
            case in cases(),
            (which, by) in (0..9usize, -9..9isize),
        ) {
            let to = in_room(case.room, case.sorted);
            let shown = columns(&case.layout());
            let column = shown[which % shown.len()];
            let mut table = case.table.clone();
            table.move_by(column, by, &to);
            prop_assert_eq!(table.columns[0], Name);
            prop_assert!(table.showing(&to).0.contains(&column));
            let others = |t: &Table| {
                let mut v = t.columns.clone();
                v.retain(|&c| c != column);
                v
            };
            prop_assert_eq!(others(&table), others(&case.table));
        }
    }

    /// The default table's cells in `room`, sorted by date.
    fn at(room: f32) -> Vec<(Column, f32)> {
        let t = Table::default();
        let l = t.solve(&t.full.widths, &in_room(room, Modified));
        l.cells.iter().map(|c| (c.column, c.w)).collect()
    }

    #[test]
    fn the_default_table_in_less_and_less_room() {
        // Name and Folder share what Size and Modified leave, 420 to 280.
        assert_eq!(
            at(1040.0),
            [
                (Name, 499.0),
                (Folder, 333.0),
                (Size, 60.0),
                (Modified, 112.0)
            ]
        );
        // The dates go short before anything drops.
        assert_eq!(
            at(656.0),
            [
                (Name, 320.0),
                (Folder, 160.0),
                (Size, 60.0),
                (Modified, 80.0)
            ]
        );
        // Then Name goes under the 320 it likes, to 220.
        assert_eq!(
            at(526.0),
            [
                (Name, 220.0),
                (Folder, 130.0),
                (Size, 60.0),
                (Modified, 80.0)
            ]
        );
        // Then the last column but the sorted one goes: Size, and Folder after it.
        assert_eq!(
            at(525.0),
            [(Name, 291.0), (Folder, 130.0), (Modified, 80.0)]
        );
        assert_eq!(at(420.0), [(Name, 328.0), (Modified, 80.0)]);
        // Beside the sorted column Name goes down to 120; under that it is alone.
        assert_eq!(at(212.0), [(Name, 120.0), (Modified, 80.0)]);
        assert_eq!(at(211.9), [(Name, 211.0)]);
    }

    /// The default table with `more` columns after its own, in `room`, sorted by date.
    fn table(more: &[Column], room: f32) -> (Table, Layout) {
        let mut t = Table::default();
        t.columns.extend(more);
        let l = t.solve(&t.full.widths, &in_room(room, Modified));
        (t, l)
    }

    #[test]
    fn wide_columns_give_back_their_extra_from_the_last_before_name_and_folder_shrink() {
        let mut t = Table {
            columns: vec![Name, Folder, Size, Type, Modified],
            ..Table::default()
        };
        for (c, w) in [(Size, 96.0), (Type, 200.0), (Modified, 144.0)] {
            t.full.widths[c as usize] = w;
        }
        let at = |room| {
            let l = t.solve(&t.full.widths, &in_room(room, Modified));
            let cells = l.cells.iter().map(|c| (c.x, c.w));
            cells.collect::<Vec<_>>()
        };
        // Name and Folder at their least, 320 and 130; 24 px between Size's figures and Type.
        let whole = [
            (0.0, 320.0),
            (332.0, 130.0),
            (474.0, 96.0),
            (594.0, 200.0),
            (806.0, 144.0),
        ];
        assert_eq!(at(950.0), whole);
        let less = [
            (0.0, 320.0),
            (332.0, 130.0),
            (474.0, 96.0),
            (594.0, 132.0),
            (738.0, 112.0),
        ];
        assert_eq!(at(850.0), less);
    }

    #[test]
    fn a_divider_takes_from_the_nearest_first_and_stops() {
        let (t, l) = table(&[], 1040.0);
        let widths = &t.full.widths;
        let drag = |i, dx| {
            let w = l.trade(widths, i, dx);
            [Name, Folder, Size, Modified].map(|c| w[c as usize])
        };
        // Name grows from Folder, then Size, then Modified, each down to its least.
        assert_eq!(drag(0, 100.0), [599.0, 233.0, 60.0, 112.0]);
        assert_eq!(drag(0, 255.0), [754.0, 80.0, 58.0, 112.0]);
        assert_eq!(drag(0, 900.0), [790.0, 80.0, 54.0, 80.0]);
        // Size stops at its most.
        assert_eq!(drag(1, -10.0), [499.0, 323.0, 70.0, 112.0]);
        assert_eq!(drag(1, -90.0), [499.0, 297.0, 96.0, 112.0]);
        // Back at the press, the table is as it was, not as it was laid out.
        assert_eq!(drag(0, 0.0), [420.0, 280.0, 60.0, 112.0]);
        // There is nothing after the last cell to drag against.
        assert_eq!(drag(3, 50.0), [420.0, 280.0, 60.0, 112.0]);
    }

    #[test]
    fn a_short_date_keeps_its_width_and_a_folder_not_shown_its_share() {
        let (t, l) = table(&[], 420.0);
        assert!(l.short_dates && l.dropped == [Folder, Size]);
        let mut widths = t.full.widths;
        widths[Modified as usize] = 130.0;
        let l = t.solve(&widths, &in_room(420.0, Modified));
        assert_eq!(
            l.trade(&widths, 0, -50.0),
            widths,
            "a short date cannot grow"
        );
        let l = t.solve(&widths, &in_room(525.0, Modified));
        assert_eq!(columns(&l), [Name, Folder, Modified]);
        let new = l.trade(&widths, 0, 30.0);
        assert_eq!(new[..4], [321.0, 100.0, 60.0, 130.0]);
        // Name beside Size alone, with Folder off: Name is 328 wide in a room of 400.
        let mut t = t;
        t.toggle(Folder, &in_room(400.0, Size));
        t.toggle(Modified, &in_room(400.0, Size));
        let l = t.solve(&widths, &in_room(400.0, Size));
        assert_eq!(columns(&l), [Name, Size]);
        let new = l.trade(&widths, 0, -10.0);
        assert_eq!((new[Name as usize], new[Size as usize]), (318.0, 70.0));
        assert_eq!(new[Folder as usize], (280.0f32 * 318.0 / 420.0).round());
        assert_eq!(new[Modified as usize], 130.0);
    }

    #[test]
    fn fit_and_nudge_take_from_name_and_folder() {
        let (t, l) = table(&[], 1040.0);
        let after = |widths: Widths| {
            let l = t.solve(&widths, &in_room(1040.0, Modified));
            l.cells.iter().map(|c| c.w).collect::<Vec<_>>()
        };
        let fit = |c, natural| after(l.fit(&t.full.widths, c, natural));
        // The widest name takes no more of Folder than leaves it 130, and the other way round.
        assert_eq!(fit(Name, 510.2), [511.0, 321.0, 60.0, 112.0]);
        assert_eq!(fit(Name, 2000.0), [702.0, 130.0, 60.0, 112.0]);
        assert_eq!(fit(Folder, 200.0), [632.0, 200.0, 60.0, 112.0]);
        assert_eq!(fit(Folder, 2000.0), [320.0, 512.0, 60.0, 112.0]);
        // What another column takes they give in proportion.
        assert_eq!(fit(Modified, 118.0), [496.0, 330.0, 60.0, 118.0]);
        let nudge = |c, wider| after(l.nudge(&t.full.widths, c, wider));
        assert_eq!(nudge(Name, true), [523.0, 309.0, 60.0, 112.0]);
        assert_eq!(nudge(Folder, true), [475.0, 357.0, 60.0, 112.0]);
        assert_eq!(nudge(Size, true), [485.0, 323.0, 84.0, 112.0]);
        assert_eq!(nudge(Size, false), [503.0, 335.0, 54.0, 112.0]);
        assert_eq!(
            l.nudge(&t.full.widths, Type, true),
            t.full.widths,
            "not shown"
        );
        let (t, l) = table(&[], 420.0);
        assert_eq!(
            l.nudge(&t.full.widths, Modified, true),
            t.full.widths,
            "short"
        );
    }

    #[test]
    fn a_column_ticked_is_seen_and_one_the_index_lacks_waits_at_the_end() {
        let mut t = Table::default();
        t.toggle(Type, &in_room(1040.0, Modified));
        assert_eq!(t.columns, [Name, Folder, Size, Modified, Type]);
        // The summon window has room for it too, and not for one more: that goes where it
        // shows, and the last but the sorted one gives way.
        let summon = in_room(656.0, Modified);
        assert!(t.solve(&t.summon.widths, &summon).dropped.is_empty());
        t.toggle(Extension, &summon);
        assert_eq!(t.columns, [Name, Folder, Size, Modified, Extension, Type]);
        assert_eq!(t.solve(&t.summon.widths, &summon).dropped, [Type]);
        // Not in the index: neither shown nor said to have no room.
        let bare = Fitting {
            kept: AttrSet::EMPTY,
            ..in_room(1040.0, Modified)
        };
        t.toggle(Owner, &bare);
        assert_eq!(t.columns.last(), Some(&Owner));
        let l = t.solve(&t.full.widths, &bare);
        assert!(l.dropped.is_empty() && !columns(&l).contains(&Owner));
        t.toggle(Name, &bare);
        assert_eq!(t.columns[0], Name, "Name stays");
    }

    #[test]
    fn a_column_moves_among_those_that_show() {
        // Created is not in the index, and Owner and Type have no room.
        let to = Fitting {
            kept: every().without(SortBy::Created.needs()),
            ..in_room(560.0, Modified)
        };
        let start = [Name, Folder, Created, Size, Modified, Owner, Type];
        let table = Table {
            columns: start.to_vec(),
            ..Table::default()
        };
        let l = table.solve(&table.full.widths, &to);
        assert_eq!(columns(&l), [Name, Folder, Size, Modified]);
        let moved = |c, by| {
            let mut t = table.clone();
            t.move_by(c, by, &to);
            t.columns
        };
        assert_eq!(
            moved(Size, -1),
            [Name, Size, Folder, Created, Modified, Owner, Type]
        );
        assert_eq!(
            moved(Folder, 1),
            [Name, Created, Size, Folder, Modified, Owner, Type]
        );
        // To the end of what shows, not among the dropped ones.
        assert_eq!(
            moved(Folder, 9),
            [Name, Created, Size, Modified, Folder, Owner, Type]
        );
        // Without the room for the wider gap after figures, it stays before them.
        let mut t = table.clone();
        t.move_by(Folder, 9, &Fitting { room: 530.0, ..to });
        assert_eq!(t.columns[..4], [Name, Created, Folder, Size]);
        // Nothing moves past Name, nor Name itself.
        assert_eq!(moved(Folder, -1), start);
        assert_eq!(moved(Name, 1), start);
        assert_eq!(moved(Modified, 1), start);
        assert_eq!(moved(Owner, -1), start, "it does not show");
        let mut t = table.clone();
        t.move_before(Modified, Some(Name), &to);
        assert_eq!(t.columns[..3], [Name, Modified, Folder]);
    }

    #[test]
    fn a_phone_s_row_has_three_columns_under_the_name_and_the_order_s_at_its_end() {
        let all = |columns: &[Column]| Table {
            columns: columns.to_vec(),
            ..Table::default()
        };
        let new = Table::default();
        let three = all(&[Name, Folder, Modified]);
        let many = all(&[Name, Type, Owner, Size, Folder, Modified, Marks]);
        for (table, sorted, under, end) in [
            // A new table: the folder and the size under the name, and the date.
            (&new, Modified, &[Folder, Size][..], Modified),
            (&new, Name, &[Folder, Size], Modified),
            (&new, Folder, &[Folder, Size], Modified),
            // The order's column shows ticked or not, and the date it stands for goes under.
            (&new, Size, &[Folder, Modified], Size),
            (&three, Size, &[Folder, Modified], Size),
            // The first three in the table's order, not counting the one at the end.
            (&many, Name, &[Type, Owner, Size], Modified),
            (&many, Owner, &[Type, Size, Folder], Owner),
            (&all(&[Name]), Name, &[], Modified),
        ] {
            let to = phone(sorted);
            let made = format!("{:?} by {sorted:?}", table.columns);
            assert_eq!(table.under(&to), under, "{made}");
            assert_eq!(to.end(), Some(end), "{made}");
        }
        assert_eq!(
            in_room(300.0, Size).end(),
            None,
            "a table has no such place"
        );
        // What the index lacks takes no place, not even while the rows are still ordered by it.
        let bare = Fitting {
            kept: AttrSet::EMPTY,
            ..phone(Owner)
        };
        assert_eq!(many.under(&bare), [Type, Size, Folder]);
        assert_eq!(bare.end(), Some(Modified));
        // The one at the end is not said to have no room, and the fourth is.
        let l = many.solve(&many.full.widths, &phone(Modified));
        assert_eq!(l.dropped, [Folder, Marks]);
    }

    #[test]
    fn a_field_ticked_or_moved_on_a_phone_is_seen() {
        let to = phone(Modified);
        let mut t = Table::default();
        t.toggle(Type, &to);
        assert_eq!(t.columns, [Name, Folder, Size, Modified, Type]);
        assert_eq!(t.under(&to), [Folder, Size, Type]);
        // The fourth takes the last place that shows, and what was there waits.
        t.toggle(Owner, &to);
        assert_eq!(t.under(&to), [Folder, Size, Owner]);
        assert_eq!(t.columns.last(), Some(&Type));
        // One that waits comes in the same way.
        t.move_by(Type, 1, &to);
        assert_eq!(t.under(&to), [Folder, Size, Owner]);
        t.move_by(Type, -1, &to);
        assert_eq!(t.under(&to), [Folder, Size, Type]);
        t.move_by(Type, -1, &to);
        assert_eq!(t.under(&to), [Folder, Type, Size]);
        t.move_by(Folder, 1, &to);
        assert_eq!(t.under(&to), [Type, Folder, Size]);
        // The one at the end has its place from the order, not from the table.
        let was = t.clone();
        for by in [-1, 1] {
            t.move_by(Modified, by, &to);
            assert_eq!(t, was);
        }
        // Ticked or not, it stays there: only what is under the name can change.
        t.toggle(Modified, &to);
        assert!(!t.columns.contains(&Modified) && to.end() == Some(Modified));
        t.toggle(Modified, &to);
        assert_eq!(t.under(&to), was.under(&to));
    }

    #[test]
    fn a_layout_scaled_for_larger_text_shows_the_same_wider() {
        let (table, layout) = table(&[Type], 1000.0);
        let big = layout.clone().scaled(1.5);
        assert_eq!(columns(&big), columns(&layout));
        for (c, of) in big.cells.iter().zip(&layout.cells) {
            assert_eq!((c.x, c.w), (of.x * 1.5, of.w * 1.5));
            assert_eq!(big.short(c), layout.short(of), "{c:?}");
        }
        assert!(!big.short(&big.cells[3]), "a date in full");
        // Made too narrow for that, it is short at any size.
        let mut widths = table.full.widths;
        widths[Modified as usize] = 100.0;
        let narrow = table.solve(&widths, &in_room(1000.0, Modified));
        assert!(narrow.short(&narrow.cells[3]));
        let big = narrow.scaled(1.5);
        assert!(big.short(&big.cells[3]));
        assert_eq!(layout.clone().scaled(1.0), layout);
    }

    /// The table that `said`, the value of each key, reads as.
    fn read(said: &[(&str, &'static str)]) -> Table {
        Table::parse(|key| said.iter().find(|(k, _)| *k == key).map(|(_, v)| *v))
    }

    #[test]
    fn a_table_reads_as_far_as_it_makes_sense() {
        let columns = |v| read(&[(store::PREF_TABLE_COLUMNS, v)]).columns;
        assert_eq!(columns("size, type,none,size,name"), [Name, Size, Type]);
        for nothing in ["", "from_later", ",,"] {
            assert_eq!(columns(nothing), Table::default().columns, "{nothing:?}");
        }
        let t = read(&[
            (
                store::PREF_TABLE_WIDTHS,
                "name:1e9,folder:inf,size:70.6,type:-3,owner,x:5,marks:NaN",
            ),
            (store::PREF_TABLE_WIDTHS_SUMMON, "name:200"),
        ]);
        let mut widths = START;
        widths[Name as usize] = 4000.0;
        widths[Size as usize] = 71.0;
        widths[Type as usize] = 56.0;
        assert_eq!(t.full.widths, widths);
        assert_eq!(t.summon.widths[..2], [200.0, 280.0], "each window its own");
        for (said, row) in [
            ("36", 36.0),
            ("200", 72.0),
            ("0", 24.0),
            ("tall", 28.0),
            ("NaN", 28.0),
        ] {
            assert_eq!(read(&[(store::PREF_TABLE_ROW, said)]).row, row, "{said}");
        }
        for (said, large) in [("large", true), ("normal", false), ("88", false)] {
            let t = read(&[(store::PREF_TABLE_TOUCH_ROW, said)]);
            assert_eq!((t.large, t.row), (large, tk::ROW), "{said}");
        }
        for (said, on) in [
            ("", (true, true)),
            ("full,summon", (true, true)),
            ("summon", (false, true)),
            ("full", (true, false)),
            ("none", (false, false)),
            ("from_later", (true, true)),
            (" ", (true, true)),
        ] {
            let t = read(&[(store::PREF_TABLE_HEADER, said)]);
            assert_eq!((t.full.header, t.summon.header), on, "{said:?}");
        }
    }

    #[test]
    fn a_table_is_saved_as_words() {
        let said = Table::default().format();
        let widths = "name:420,folder:280,size:60,modified:112,type:100,ext:76,created:112,\
                      opened:112,owner:84,marks:92";
        assert_eq!(
            said.each_ref().map(|(_, v)| v.as_str()),
            [
                "name,folder,size,modified",
                widths,
                widths,
                "28",
                "normal",
                "full,summon"
            ]
        );
        for full in [true, false] {
            for summon in [true, false] {
                let mut t = Table {
                    columns: vec![Name, Marks],
                    row: 44.0,
                    large: full,
                    ..Table::default()
                };
                (t.full.header, t.summon.header) = (full, summon);
                t.summon.widths[Name as usize] = 200.0;
                assert_eq!(again(&t), t);
            }
        }
    }
}
