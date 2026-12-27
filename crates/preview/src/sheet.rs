//! A spreadsheet's grid as Excel would show it: values through their number formats, the cell
//! styles (font, fill, borders, alignment), merged cells and column widths.
//!
//! Styles, merges and widths come from .xlsx/.xlsm files; .xls, .xlsb and .ods show their values
//! (and .xls its merges) in a plain grid. Reading stops at the rows asked for, so the first
//! screen of a 100k-row sheet costs about 0.5 ms (measured 2026-12-05); "load more" asks again
//! for more rows. Merged ranges sit after the cell data in the file, so finding them reads the
//! rest of the sheet's XML without building its values.

use std::collections::HashMap;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::Path;
use std::sync::Arc;

use calamine::{Data, DataRef, Reader, Sheets};
use quick_xml::events::Event;

use crate::xml::{attr, inflates_past, part};
use crate::{Error, Result, Rgb, MAX_INFLATE};

/// Excel's default column width, in characters of the default font.
pub const DEFAULT_WIDTH: f32 = 8.43;
/// The longest text kept per cell; the pane cannot show more in one cell anyway.
pub const MAX_CELL_TEXT: usize = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Line {
    #[default]
    None,
    Hair,
    Thin,
    Medium,
    Thick,
    Double,
    Dashed,
    Dotted,
}

impl Line {
    /// Stroke width in pixels at 100%.
    pub fn width(self) -> f32 {
        match self {
            Line::None => 0.0,
            Line::Hair | Line::Thin | Line::Dashed | Line::Dotted => 1.0,
            Line::Medium => 2.0,
            Line::Thick | Line::Double => 3.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Edge {
    pub line: Line,
    pub color: Option<Rgb>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HAlign {
    /// Text left, numbers right, true/false centred: resolved per cell into [`Cell::align`].
    #[default]
    General,
    Left,
    Center,
    Right,
    /// Repeat the text to fill the cell.
    Fill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VAlign {
    Top,
    Center,
    #[default]
    Bottom,
}

/// How a cell looks. `looks[0]` of a [`Grid`] is the default look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Font size in points; `None` is the workbook's default.
    pub size: Option<f32>,
    pub font: Option<String>,
    pub color: Option<Rgb>,
    pub fill: Option<Rgb>,
    pub left: Edge,
    pub right: Edge,
    pub top: Edge,
    pub bottom: Edge,
    pub h: HAlign,
    pub v: VAlign,
    pub wrap: bool,
    /// Indent in steps of about three characters.
    pub indent: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub row: u32,
    pub col: u32,
    /// The value as its number format shows it.
    pub text: String,
    /// Index into [`Grid::looks`].
    pub look: u16,
    /// The look's alignment with General resolved for this value.
    pub align: HAlign,
    /// A colour from the number format (`[Red]` for negatives), which beats the font colour.
    pub color: Option<Rgb>,
}

/// A merged range, inclusive, in sheet coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Merge {
    pub row: u32,
    pub col: u32,
    pub last_row: u32,
    pub last_col: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Grid {
    pub sheets: Vec<String>,
    /// Index into `sheets` of the sheet shown.
    pub sheet: usize,
    /// Rows `0..rows` and columns `0..cols` (from A1) are covered by `cells`.
    pub rows: u32,
    pub cols: u32,
    /// The sheet's used size, as far as the file says without reading it all.
    pub total_rows: u32,
    pub total_cols: u32,
    /// Width of each of the `cols` columns, in characters of the default font; 0 is hidden.
    pub widths: Vec<f32>,
    /// Non-empty cells in row-major order.
    pub cells: Vec<Cell>,
    pub looks: Vec<Look>,
    /// Merged ranges that touch the rows and columns shown.
    pub merges: Vec<Merge>,
    /// The workbook's default font size in points.
    pub font_size: f32,
}

impl Grid {
    /// More rows exist past the ones held.
    pub fn more_rows(&self) -> bool {
        self.total_rows > self.rows
    }
}

/// Column width in pixels for a width in characters, as Excel converts it with a default font
/// whose digits are `digit_px` wide (7 for Calibri 11 at 100%).
pub fn width_px(chars: f32, digit_px: f32) -> f32 {
    if chars <= 0.0 {
        return 0.0;
    }
    ((chars * digit_px + 5.0) / digit_px * 256.0).trunc() / 256.0 * digit_px
}

/// Reads rows `0..max_rows` and columns `0..max_cols` of one sheet (`None`: the first visible
/// sheet).
pub fn read(path: &Path, sheet: Option<usize>, max_rows: u32, max_cols: u32) -> Result<Grid> {
    crate::guarded(|| {
        let len = crate::file_len(path)?;
        if len > crate::MAX_FILE {
            return Err(Error::TooBig);
        }
        match within_reason(path)? {
            None => {
                let wb = calamine::open_workbook_auto(path).map_err(sheet_err)?;
                let file = || Ok(BufReader::new(std::fs::File::open(path)?));
                grid_of(wb, file, sheet, max_rows, max_cols)
            }
            Some(copy) => {
                let copy = Cursor::new(Arc::<[u8]>::from(copy));
                calamine::open_workbook_auto_from_rs(copy.clone())
                    .map_err(sheet_err)
                    .and_then(|wb| grid_of(wb, || Ok(copy), sheet, max_rows, max_cols))
                    // What was cut off is what it lacks.
                    .map_err(|_| Error::TooBig)
            }
        }
    })
}

/// One sheet's grid. `file` gives the workbook's bytes again, for what calamine leaves out.
fn grid_of<R: Read + Seek, F: Read + Seek>(
    mut wb: Sheets<R>,
    file: impl FnOnce() -> Result<F>,
    sheet: Option<usize>,
    max_rows: u32,
    max_cols: u32,
) -> Result<Grid> {
    let names = wb.sheet_names();
    if names.is_empty() {
        return Err(Error::Broken("no sheets".into()));
    }
    let index = match sheet {
        Some(i) if i < names.len() => i,
        Some(_) => return Err(Error::Broken("no such sheet".into())),
        None => wb
            .sheets_metadata()
            .iter()
            .position(|s| s.visible == calamine::SheetVisible::Visible)
            .unwrap_or(0),
    };
    let name = names[index].clone();
    let mut grid = Grid {
        sheets: names,
        sheet: index,
        font_size: 11.0,
        ..Grid::default()
    };
    match &mut wb {
        Sheets::Xlsx(x) => {
            let layout = xlsx_layout(file()?, &name);
            xlsx_cells(x, &name, max_rows, max_cols, &mut grid)?;
            xlsx_widths(&layout.head, &mut grid);
            keep_merges(&mut grid, layout.merges);
        }
        Sheets::Xlsb(x) => xlsb_cells(x, &name, max_rows, max_cols, &mut grid)?,
        Sheets::Xls(x) => {
            let merges = x.merge_cells_by_sheet_name(&name).unwrap_or_default();
            let range = x.worksheet_range(&name).map_err(sheet_err)?;
            range_cells(&range, max_rows, max_cols, &mut grid);
            keep_merges(&mut grid, merges);
        }
        other => {
            let range = other.worksheet_range(&name).map_err(sheet_err)?;
            range_cells(&range, max_rows, max_cols, &mut grid);
        }
    }
    if grid.widths.len() < grid.cols as usize {
        grid.widths.resize(grid.cols as usize, DEFAULT_WIDTH);
    }
    grid.widths.truncate(grid.cols as usize);
    Ok(grid)
}

/// A copy of the workbook at `path` with each part cut at its [`cap_of`], for calamine to read in
/// its place; `None` when no part is longer and the file itself will do. calamine reads some
/// parts whole and holds a cell however long it is. A long sheet still shows its first rows. An
/// .ods is refused where it repeats its cells past reason.
///
/// This keeps large workbooks and plain zip bombs out of memory. A file made for it can still
/// have calamine copy one long text many times over: only a limit on the process would stop that.
///
/// An .xls is no zip and passes: calamine holds all the cells between the first and the last of
/// each of its sheets, up to 100 million.
fn within_reason(path: &Path) -> Result<Option<Vec<u8>>> {
    /// The copy holds this many cut parts at most.
    const MOST_LONG: usize = 4;
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let Ok(mut z) = zip::ZipArchive::new(BufReader::new(file)) else {
        return Ok(None);
    };
    let cells = z.index_for_name("content.xml");
    let mut long = Vec::new();
    let mut packed = 0;
    for i in 0..z.len() {
        let name = z.name_for_index(i).transpose()?;
        let cap = name.map_or(MAX_INFLATE, |n| cap_of(&n));
        packed += z.by_index_raw(i)?.compressed_size();
        if packed > len {
            return Err(Error::Broken("its parts overlap".into()));
        }
        if inflates_past(&mut z, i, cap)? {
            long.push(i);
            if cells == Some(i) || long.len() > MOST_LONG {
                return Err(Error::TooBig);
            }
        }
    }
    if let Some(i) = cells {
        check_ods_cells(BufReader::new(z.by_index(i)?))?;
    }
    if long.is_empty() {
        return Ok(None);
    }
    let mut copy = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..z.len() {
        if long.contains(&i) {
            let part = z.by_index(i)?;
            let name = part.name()?.to_string();
            copy.start_file(name.as_str(), stored)?;
            std::io::copy(&mut part.take(cap_of(&name)), &mut copy)?;
        } else {
            copy.raw_copy_file(z.by_index_raw(i)?)?;
        }
    }
    Ok(Some(copy.finish()?.into_inner()))
}

/// How many bytes of a workbook's part to read: [`MAX_INFLATE`], and less of the styles, where
/// calamine makes some 300 bytes of an empty tag of five.
fn cap_of(part: &str) -> u64 {
    if part.to_ascii_lowercase().ends_with("styles.xml") {
        MAX_INFLATE / 4
    } else {
        MAX_INFLATE
    }
}

/// The most cells the sheets of an .ods may hold, empty ones between others counted: calamine
/// makes each of them, and a file can repeat one cell over a whole sheet. As many as a sheet of
/// an .xls has.
const MAX_ODS_CELLS: u64 = 65_536 * 256;
/// The most rows and columns a sheet has; calamine cuts repeats there.
const MAX_ROWS: u64 = 1_048_576;
const MAX_COLUMNS: u64 = 16_384;

fn check_ods_cells(content: impl std::io::BufRead) -> Result<()> {
    let repeated = |e: &quick_xml::events::BytesStart<'_>, of: &str| -> u64 {
        attr(e, of).and_then(|n| n.parse().ok()).unwrap_or(1)
    };
    let mut r = quick_xml::Reader::from_reader(content);
    let mut buf = Vec::new();
    let mut total = 0u64;
    // Of the table: its rows, those up to the last with a value, and its widest row.
    let (mut rows, mut used_rows, mut width) = (0u64, 0u64, 0u64);
    // Cells of the row so far.
    let mut cells = 0u64;
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) => match e.local_name().as_ref() {
                "table" => {
                    total = total.saturating_add(used_rows.saturating_mul(width));
                    (rows, used_rows, width) = (0, 0, 0);
                }
                "table-row" => {
                    let times = repeated(&e, "number-rows-repeated").min(MAX_ROWS);
                    rows = rows.saturating_add(times);
                    cells = 0;
                }
                "table-cell" | "covered-table-cell" => {
                    cells = cells.saturating_add(repeated(&e, "number-columns-repeated"));
                    cells = cells.min(MAX_COLUMNS);
                    let value = e.attributes().flatten().any(|a| {
                        let name = a.key.local_name();
                        let name: &str = name.as_ref();
                        name.ends_with("value") || name == "value-type" || name == "formula"
                    });
                    if value {
                        used_rows = rows;
                        width = width.max(cells);
                    }
                }
                _ => {}
            },
            // calamine says what is wrong with it.
            Ok(Event::Eof) | Err(_) => return Ok(()),
            _ => {}
        }
        if total.saturating_add(used_rows.saturating_mul(width)) > MAX_ODS_CELLS {
            return Err(Error::TooBig);
        }
        buf.clear();
    }
}

fn sheet_err(e: impl std::fmt::Display) -> Error {
    let s = e.to_string();
    if s.to_ascii_lowercase().contains("password") || s.contains("ncrypt") {
        Error::Encrypted
    } else {
        Error::Broken(s)
    }
}

fn keep_merges(grid: &mut Grid, merges: Vec<calamine::Dimensions>) {
    grid.merges = merges
        .into_iter()
        .map(|d| Merge {
            row: d.start.0,
            col: d.start.1,
            last_row: d.end.0,
            last_col: d.end.1,
        })
        .filter(|m| m.row < grid.rows && m.col < grid.cols)
        .collect();
}

/// As many cells as fit in the rows and columns asked for: a file may name one again and again.
fn most_cells(max_rows: u32, max_cols: u32) -> usize {
    max_rows as usize * max_cols as usize
}

/// Cells of an .xlsx through the streaming reader, with their styles.
fn xlsx_cells<R: Read + Seek>(
    x: &mut calamine::Xlsx<R>,
    name: &str,
    max_rows: u32,
    max_cols: u32,
    grid: &mut Grid,
) -> Result<()> {
    let mut r = x.worksheet_cells_reader(name).map_err(sheet_err)?;
    let dims = r.dimensions();
    // Excel allows a workbook 65,490 cell formats.
    let styles: Vec<calamine::Style> = r.styles().iter().take(65_490).cloned().collect();
    if let Some(f) = styles
        .first()
        .and_then(|s| s.font.as_ref())
        .and_then(|f| f.size)
    {
        grid.font_size = f as f32;
    }
    grid.looks.push(Look::default());
    let mut look_of: HashMap<usize, u16> = HashMap::new();
    let (mut last_row, mut last_col) = (dims.end.0, dims.end.1);
    let mut used = dims.start != dims.end || dims.end != (0, 0);
    while let Some((cell, sid)) = r.next_cell_with_style_id().map_err(sheet_err)? {
        let (row, col) = cell.get_position();
        if row >= max_rows {
            // A row past the window: there are more, whatever the dimension tag claimed.
            last_row = last_row.max(row);
            break;
        }
        used = true;
        last_row = last_row.max(row);
        last_col = last_col.max(col);
        if col >= max_cols {
            continue;
        }
        if grid.cells.len() >= most_cells(max_rows, max_cols) {
            break;
        }
        let style = styles.get(sid);
        let value = cell.get_value();
        if matches!(value, DataRef::Empty) && style.is_none_or(|s| !s.has_visible_properties()) {
            continue;
        }
        let look = match look_of.get(&sid) {
            Some(&l) => l,
            None => {
                let l = style.map(look_from).unwrap_or_default();
                let i = match grid.looks.iter().position(|x| *x == l) {
                    Some(i) => i as u16,
                    None => {
                        grid.looks.push(l);
                        (grid.looks.len() - 1).min(u16::MAX as usize) as u16
                    }
                };
                look_of.insert(sid, i);
                i
            }
        };
        let code = style
            .and_then(|s| s.number_format.as_ref())
            .map(|n| n.format_code.as_str());
        let (text, kind, color) = show(&data_of(value), code);
        let h = grid.looks[look as usize].h;
        grid.cells.push(Cell {
            row,
            col,
            text,
            look,
            align: resolve(h, kind),
            color,
        });
    }
    if used {
        grid.total_rows = last_row + 1;
        grid.total_cols = last_col + 1;
    }
    grid.rows = grid.total_rows.min(max_rows);
    grid.cols = grid.total_cols.min(max_cols);
    Ok(())
}

fn data_of(v: &DataRef<'_>) -> Data {
    match v {
        DataRef::Int(i) => Data::Int(*i),
        DataRef::Float(f) => Data::Float(*f),
        DataRef::String(s) => Data::String(s.clone()),
        DataRef::SharedString(s) => Data::String(s.to_string()),
        DataRef::Bool(b) => Data::Bool(*b),
        DataRef::DateTime(d) => Data::DateTime(*d),
        DataRef::DateTimeIso(s) => Data::DateTimeIso(s.clone()),
        DataRef::DurationIso(s) => Data::DurationIso(s.clone()),
        DataRef::Error(e) => Data::Error(e.clone()),
        DataRef::Empty => Data::Empty,
    }
}

/// Values of an .xlsb through the streaming reader.
fn xlsb_cells<R: Read + Seek>(
    x: &mut calamine::Xlsb<R>,
    name: &str,
    max_rows: u32,
    max_cols: u32,
    grid: &mut Grid,
) -> Result<()> {
    let mut r = x.worksheet_cells_reader(name).map_err(sheet_err)?;
    let end = r.dimensions().end;
    grid.looks.push(Look::default());
    while let Some(cell) = r.next_cell().map_err(sheet_err)? {
        let (row, col) = cell.get_position();
        // Past the window there are more rows, whatever the dimension record claimed.
        grid.total_rows = grid.total_rows.max(row + 1);
        if row >= max_rows {
            grid.total_rows = grid.total_rows.max(end.0.saturating_add(1));
            break;
        }
        grid.total_cols = grid.total_cols.max(col + 1);
        if col < max_cols && !matches!(cell.get_value(), DataRef::Empty) {
            if grid.cells.len() >= most_cells(max_rows, max_cols) {
                break;
            }
            grid.cells
                .push(plain_cell(row, col, &data_of(cell.get_value())));
        }
    }
    grid.rows = grid.total_rows.min(max_rows);
    grid.cols = grid.total_cols.min(max_cols);
    Ok(())
}

/// Cells of a whole-range reader (.xls, .ods): values only.
fn range_cells(range: &calamine::Range<Data>, max_rows: u32, max_cols: u32, grid: &mut Grid) {
    grid.looks.push(Look::default());
    if let Some((r, c)) = range.end() {
        grid.total_rows = r + 1;
        grid.total_cols = c + 1;
    }
    grid.rows = grid.total_rows.min(max_rows);
    grid.cols = grid.total_cols.min(max_cols);
    let (r0, c0) = range.start().unwrap_or((0, 0));
    for (r, c, v) in range.used_cells() {
        let (row, col) = (r0 + r as u32, c0 + c as u32);
        if row >= grid.rows {
            break;
        }
        if col >= grid.cols {
            continue;
        }
        grid.cells.push(plain_cell(row, col, v));
    }
}

/// A value in the default look.
fn plain_cell(row: u32, col: u32, v: &Data) -> Cell {
    let (text, kind, color) = show(v, None);
    Cell {
        row,
        col,
        text,
        look: 0,
        align: resolve(HAlign::General, kind),
        color,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ValueKind {
    Text,
    Number,
    Bool,
    Error,
}

fn resolve(h: HAlign, kind: ValueKind) -> HAlign {
    match (h, kind) {
        (HAlign::General, ValueKind::Number) => HAlign::Right,
        (HAlign::General, ValueKind::Bool | ValueKind::Error) => HAlign::Center,
        (HAlign::General, ValueKind::Text) => HAlign::Left,
        (h, _) => h,
    }
}

/// A value as its format code shows it, its kind, and the format's colour for it.
fn show(v: &Data, code: Option<&str>) -> (String, ValueKind, Option<Rgb>) {
    let number = |x: f64| -> (String, ValueKind, Option<Rgb>) {
        let code = code.filter(|c| !c.is_empty()).unwrap_or("General");
        let text = ssfmt::format_default(x, code).unwrap_or_else(|_| general(x));
        (text, ValueKind::Number, format_color(code, x))
    };
    let (mut text, kind, color) = match v {
        Data::Empty => (String::new(), ValueKind::Text, None),
        Data::Int(i) => number(*i as f64),
        Data::Float(f) => number(*f),
        Data::DateTime(d) => {
            let x = d.as_f64();
            // A date with no format of its own (.xls and .xlsb hand these over bare).
            let fallback = if d.is_duration() {
                "[h]:mm:ss"
            } else if x.fract() == 0.0 {
                "yyyy-mm-dd"
            } else if x < 1.0 {
                "hh:mm:ss"
            } else {
                "yyyy-mm-dd hh:mm"
            };
            match code.filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("general")) {
                Some(_) => number(x),
                None => {
                    let text = ssfmt::format_default(x, fallback).unwrap_or_else(|_| general(x));
                    (text, ValueKind::Number, None)
                }
            }
        }
        Data::Bool(b) => (
            (if *b { "TRUE" } else { "FALSE" }).to_string(),
            ValueKind::Bool,
            None,
        ),
        Data::Error(e) => (e.to_string(), ValueKind::Error, None),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => {
            (s.clone(), ValueKind::Text, None)
        }
    };
    if text.len() > MAX_CELL_TEXT {
        let cut = (0..=MAX_CELL_TEXT)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        // A copy, since a string cut short keeps the room it had.
        text = text[..cut].to_string();
    }
    (text, kind, color)
}

/// Excel's General format for when a code does not parse: up to 11 significant characters.
fn general(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e11 {
        format!("{}", x as i64)
    } else {
        let s = format!("{x:.10}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// The colour a format's section gives a value: `[Red]` and the like. Sections are positive;
/// negative; zero; text. Conditional sections are left to ssfmt and get no colour here.
fn format_color(code: &str, x: f64) -> Option<Rgb> {
    if !code.contains('[') {
        return None;
    }
    let f = ssfmt::NumberFormat::parse(code).ok()?;
    let s = f.sections();
    if s.iter().any(|s| s.condition.is_some()) {
        return None;
    }
    let sec = match s.len() {
        0 => return None,
        1 => &s[0],
        2 => &s[if x < 0.0 { 1 } else { 0 }],
        _ => {
            &s[if x < 0.0 {
                1
            } else if x == 0.0 {
                2
            } else {
                0
            }]
        }
    };
    use ssfmt::ast::{Color, NamedColor as N};
    Some(match sec.color? {
        Color::Named(n) => match n {
            N::Black => Rgb(0, 0, 0),
            N::Blue => Rgb(0, 0, 255),
            N::Cyan => Rgb(0, 255, 255),
            N::Green => Rgb(0, 128, 0),
            N::Magenta => Rgb(255, 0, 255),
            N::Red => Rgb(255, 0, 0),
            N::White => Rgb(255, 255, 255),
            N::Yellow => Rgb(255, 255, 0),
        },
        Color::Indexed(i) => indexed(i)?,
    })
}

/// The first colours of the legacy 56-colour palette that `[ColorN]` picks from.
fn indexed(i: u8) -> Option<Rgb> {
    const P: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (255, 255, 255),
        (255, 0, 0),
        (0, 255, 0),
        (0, 0, 255),
        (255, 255, 0),
        (255, 0, 255),
        (0, 255, 255),
        (128, 0, 0),
        (0, 128, 0),
        (0, 0, 128),
        (128, 128, 0),
        (128, 0, 128),
        (0, 128, 128),
        (192, 192, 192),
        (128, 128, 128),
    ];
    let (r, g, b) = *P.get((i as usize).checked_sub(1)?)?;
    Some(Rgb(r, g, b))
}

fn rgb(c: &calamine::Color) -> Rgb {
    Rgb(c.red, c.green, c.blue)
}

fn edge(b: &calamine::Border) -> Edge {
    use calamine::BorderStyle as B;
    let line = match b.style {
        B::None => Line::None,
        B::Hair => Line::Hair,
        B::Thin => Line::Thin,
        B::Medium | B::MediumDashed | B::MediumDashDot | B::MediumDashDotDot | B::SlantDashDot => {
            Line::Medium
        }
        B::Thick => Line::Thick,
        B::Double => Line::Double,
        B::Dashed | B::DashDot | B::DashDotDot => Line::Dashed,
        B::Dotted => Line::Dotted,
        _ => Line::Thin,
    };
    Edge {
        line,
        color: (line != Line::None)
            .then(|| b.color.as_ref().map(rgb))
            .flatten(),
    }
}

fn look_from(s: &calamine::Style) -> Look {
    let mut l = Look::default();
    if let Some(f) = &s.font {
        l.bold = f.is_bold();
        l.italic = f.is_italic();
        l.underline = f.has_underline();
        l.strike = f.has_strikethrough();
        l.size = f.size.map(|s| s as f32);
        l.font = f.name.clone();
        // Black is the default text colour; keeping it as None lets a dark theme use its own.
        l.color = f.color.as_ref().filter(|c| !c.is_black()).map(rgb);
    }
    if let Some(f) = &s.fill {
        if f.is_visible() {
            l.fill = f.get_color().map(|c| rgb(&c));
        }
    }
    if let Some(b) = &s.borders {
        l.left = edge(&b.left);
        l.right = edge(&b.right);
        l.top = edge(&b.top);
        l.bottom = edge(&b.bottom);
    }
    if let Some(a) = &s.alignment {
        use calamine::{HorizontalAlignment as H, VerticalAlignment as V};
        l.h = match a.horizontal {
            H::Left | H::Justify | H::Distributed => HAlign::Left,
            H::Center | H::CenterContinuous => HAlign::Center,
            H::Right => HAlign::Right,
            H::Fill => HAlign::Fill,
            _ => HAlign::General,
        };
        l.v = match a.vertical {
            V::Top => VAlign::Top,
            V::Center | V::Justify | V::Distributed => VAlign::Center,
            _ => VAlign::Bottom,
        };
        l.wrap = a.wrap_text;
        l.indent = a.indent.unwrap_or(0);
    }
    l
}

/// What of an .xlsx sheet's layout calamine does not give.
#[derive(Default)]
struct Layout {
    /// The start of the sheet's XML, which holds the column widths.
    head: Vec<u8>,
    merges: Vec<calamine::Dimensions>,
}

/// The layout of an .xlsx sheet. Best effort: a sheet whose part cannot be found has the
/// default widths and no merges.
fn xlsx_layout(file: impl Read + Seek, sheet: &str) -> Layout {
    let read = || {
        let mut z = zip::ZipArchive::new(file).ok()?;
        let name = xlsx_sheet_part(&mut z, sheet)?;
        Some(Layout {
            head: head_of(&mut z, &name).ok()??,
            merges: xlsx_merges(&mut z, &name).unwrap_or_default(),
        })
    };
    read().unwrap_or_default()
}

/// The merged ranges, which Excel writes after all the cell data. calamine's reader parses the
/// whole sheet's XML to reach them (100 ms for 100k rows); this only inflates it and looks for
/// the `<mergeCells` tag, then parses what follows. A sheet that inflates past the cap has none.
fn xlsx_merges<R: Read + Seek>(
    z: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Vec<calamine::Dimensions>> {
    let mut f = z.by_name(name)?;
    let finder = memchr::memmem::Finder::new(b"mergeCells");
    let mut buf = vec![0u8; 256 << 10];
    let mut keep = 0usize; // bytes carried over from the last chunk
    let mut read_total = 0u64;
    let mut tail: Option<Vec<u8>> = None;
    // Up to a damaged end, as calamine: there are no merges after it.
    while let Ok(n @ 1..) = f.read(&mut buf[keep..]) {
        read_total += n as u64;
        if read_total > crate::MAX_INFLATE {
            return Ok(Vec::new());
        }
        let have = keep + n;
        // The opening tag: `<mergeCells` or with a prefix, `<x:mergeCells`.
        let tag = finder.find_iter(&buf[..have]).find_map(|at| {
            let open = buf[..at].iter().rposition(|&b| b == b'<')?;
            let between = &buf[open + 1..at];
            (between.is_empty() || between.last() == Some(&b':') && !between.contains(&b'>'))
                .then_some(open)
        });
        if let Some(open) = tag {
            let mut t = buf[open..have].to_vec();
            let _ = f.take(crate::MAX_INFLATE).read_to_end(&mut t);
            tail = Some(t);
            break;
        }
        keep = have.min(64);
        buf.copy_within(have - keep..have, 0);
    }
    let Some(t) = tail else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    let mut r = quick_xml::Reader::from_reader(&t[..]);
    let mut b = Vec::new();
    loop {
        match r.read_event_into(&mut b) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == "mergeCell" => {
                if let Some(d) = attr(&e, "ref").and_then(|v| parse_ref(&v)) {
                    out.push(d);
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == "mergeCells" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        b.clear();
    }
    Ok(out)
}

/// `B2:D4` as zero-based (row, col) corners.
fn parse_ref(s: &str) -> Option<calamine::Dimensions> {
    fn cell(c: &str) -> Option<(u32, u32)> {
        let c = c.trim_start_matches('$');
        let split = c.find(|ch: char| ch.is_ascii_digit())?;
        let (letters, digits) = c.split_at(split);
        let mut col = 0u32;
        for ch in letters.trim_end_matches('$').chars() {
            if !ch.is_ascii_alphabetic() {
                return None;
            }
            col = col
                .checked_mul(26)?
                .checked_add(ch.to_ascii_uppercase() as u32 - 'A' as u32 + 1)?;
        }
        let row: u32 = digits.parse().ok()?;
        Some((row.checked_sub(1)?, col.checked_sub(1)?))
    }
    let (a, b) = s.split_once(':').unwrap_or((s, s));
    let (s, e) = (cell(a)?, cell(b)?);
    Some(calamine::Dimensions {
        start: (s.0.min(e.0), s.1.min(e.1)),
        end: (s.0.max(e.0), s.1.max(e.1)),
    })
}

/// Column widths (and hidden columns), from the head of the sheet's XML: the `<cols>` list comes
/// before the cell data, so this stops there.
fn xlsx_widths(xml: &[u8], grid: &mut Grid) {
    let mut widths = vec![DEFAULT_WIDTH; grid.cols as usize];
    let mut r = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "sheetFormatPr" => {
                    if let Some(w) = attr(&e, "defaultColWidth").and_then(|v| v.parse::<f32>().ok())
                    {
                        widths.iter_mut().for_each(|x| *x = w);
                    } else if let Some(b) =
                        attr(&e, "baseColWidth").and_then(|v| v.parse::<f32>().ok())
                    {
                        widths.iter_mut().for_each(|x| *x = b + 0.43 + 0.28);
                    }
                }
                "col" => {
                    let min = attr(&e, "min")
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(1);
                    let max = attr(&e, "max")
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(min);
                    let hidden = attr(&e, "hidden").is_some_and(|v| v == "1" || v == "true");
                    let w = attr(&e, "width").and_then(|v| v.parse::<f32>().ok());
                    for c in min.max(1)..=max.min(grid.cols) {
                        let slot = &mut widths[c as usize - 1];
                        if hidden {
                            *slot = 0.0;
                        } else if let Some(w) = w {
                            // Stored widths include ~5 px of padding (0.71 chars at Calibri 11).
                            *slot = (w - 0.71).max(0.0);
                        }
                    }
                }
                "sheetData" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    grid.widths = widths;
}

/// The first 64 KB of a part, enough for everything before `<sheetData>`.
fn head_of<R: Read + Seek>(z: &mut zip::ZipArchive<R>, name: &str) -> Result<Option<Vec<u8>>> {
    let f = match z.by_name(name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    f.take(64 << 10).read_to_end(&mut out)?;
    Ok(Some(out))
}

/// A sheet's part name (`xl/worksheets/sheet1.xml`) from the workbook and its links.
fn xlsx_sheet_part<R: Read + Seek>(z: &mut zip::ZipArchive<R>, sheet: &str) -> Option<String> {
    let wb = part(z, "xl/workbook.xml").ok()??;
    let mut rid = None;
    let mut r = quick_xml::Reader::from_reader(&wb[..]);
    let mut buf = Vec::new();
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == "sheet" => {
                if attr(&e, "name").as_deref() == Some(sheet) {
                    rid = e.attributes().flatten().find_map(|a| {
                        (a.key.as_ref().ends_with(":id"))
                            .then(|| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
                            .flatten()
                            .map(|v| v.into_owned())
                    });
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    let rid = rid?;
    let rels = part(z, "xl/_rels/workbook.xml.rels").ok()??;
    let mut r = quick_xml::Reader::from_reader(&rels[..]);
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e))
                if e.local_name().as_ref() == "Relationship" =>
            {
                if attr(&e, "Id").as_deref() == Some(rid.as_str()) {
                    let t = attr(&e, "Target")?;
                    return Some(match t.strip_prefix('/') {
                        Some(abs) => abs.to_string(),
                        None => format!("xl/{t}"),
                    });
                }
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
        buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testfiles;

    const NS: &str = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

    /// A styled two-sheet workbook, written the way Excel lays its parts out.
    fn workbook(d: &Path, sheet_data: &str, extra: &str) -> std::path::PathBuf {
        let p = d.join("book.xlsx");
        let types = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#;
        let root_rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
        let wb = format!(
            r#"<?xml version="1.0"?><workbook {NS}><sheets><sheet name="Hidden" sheetId="2" state="hidden" r:id="rId2"/><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#
        );
        let wb_rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#;
        // Style 0 default; 1 bold red 14pt on yellow with a thin bottom border; 2 "#,##0.00";
        // 3 date; 4 centred and wrapped; 5 the red-negative format.
        let styles = format!(
            r#"<?xml version="1.0"?><styleSheet {NS}>
            <numFmts count="2"><numFmt numFmtId="164" formatCode="yyyy-mm-dd"/><numFmt numFmtId="165" formatCode="0.0;[Red]-0.0"/></numFmts>
            <fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="14"/><color rgb="FFFF0000"/><name val="Arial"/></font></fonts>
            <fills count="3"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFFFF00"/></patternFill></fill></fills>
            <borders count="2"><border><left/><right/><top/><bottom/></border><border><left/><right/><top/><bottom style="thin"><color rgb="FF0000FF"/></bottom></border></borders>
            <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
            <cellXfs count="6">
              <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
              <xf numFmtId="0" fontId="1" fillId="2" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
              <xf numFmtId="4" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
              <xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
              <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0" applyAlignment="1"><alignment horizontal="center" vertical="top" wrapText="1"/></xf>
              <xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>
            </cellXfs></styleSheet>"#
        );
        let sst = format!(
            r#"<?xml version="1.0"?><sst {NS} count="2" uniqueCount="2"><si><t>Title</t></si><si><t>wrapped text</t></si></sst>"#
        );
        let sheet1 = format!(
            r#"<?xml version="1.0"?><worksheet {NS}><dimension ref="A1:D5"/><sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="1" width="20.71" customWidth="1"/><col min="3" max="3" width="9" hidden="1"/></cols><sheetData>{sheet_data}</sheetData>{extra}</worksheet>"#
        );
        let sheet2 = format!(
            r#"<?xml version="1.0"?><worksheet {NS}><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#
        );
        testfiles::zip(
            &p,
            &[
                ("[Content_Types].xml", types),
                ("_rels/.rels", root_rels),
                ("xl/workbook.xml", &wb),
                ("xl/_rels/workbook.xml.rels", wb_rels),
                ("xl/styles.xml", &styles),
                ("xl/sharedStrings.xml", &sst),
                ("xl/worksheets/sheet1.xml", &sheet1),
                ("xl/worksheets/sheet2.xml", &sheet2),
            ],
        );
        p
    }

    const DATA: &str = r#"
        <row r="1"><c r="A1" s="1" t="s"><v>0</v></c><c r="B1" s="1"/></row>
        <row r="2"><c r="A2" s="2"><v>1234.5</v></c><c r="B2" s="3"><v>45658</v></c><c r="C2"><v>7</v></c><c r="D2" t="b"><v>1</v></c></row>
        <row r="3"><c r="A3" s="4" t="s"><v>1</v></c><c r="B3" s="5"><v>-2.25</v></c><c r="D3" t="e"><v>#DIV/0!</v></c></row>
        <row r="5"><c r="A5"><v>0.1</v></c></row>"#;

    #[test]
    fn values_styles_merges_and_widths() {
        let d = testkit::TempDir::new();
        let p = workbook(
            &d,
            DATA,
            r#"<mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells>"#,
        );
        let g = read(&p, None, 100, 20).unwrap();
        assert_eq!(g.sheets, ["Hidden", "Data"]);
        assert_eq!(g.sheet, 1, "the hidden sheet is skipped");
        assert_eq!((g.rows, g.cols, g.total_rows, g.total_cols), (5, 4, 5, 4));
        assert_eq!(
            g.merges,
            [Merge {
                row: 0,
                col: 0,
                last_row: 0,
                last_col: 1
            }]
        );
        assert_eq!(g.widths.len(), 4);
        assert!((g.widths[0] - 20.0).abs() < 0.01, "{:?}", g.widths);
        assert_eq!(g.widths[1], DEFAULT_WIDTH);
        assert_eq!(g.widths[2], 0.0, "hidden column");

        let at = |r, c| g.cells.iter().find(|x| (x.row, x.col) == (r, c)).unwrap();
        let title = at(0, 0);
        assert_eq!(title.text, "Title");
        let look = &g.looks[title.look as usize];
        assert!(look.bold);
        assert_eq!(look.size, Some(14.0));
        assert_eq!(look.font.as_deref(), Some("Arial"));
        assert_eq!(look.color, Some(Rgb(255, 0, 0)));
        assert_eq!(look.fill, Some(Rgb(255, 255, 0)));
        assert_eq!(
            look.bottom,
            Edge {
                line: Line::Thin,
                color: Some(Rgb(0, 0, 255))
            }
        );
        assert_eq!(look.top.line, Line::None);
        // B1 has no value but its fill and border still draw under the merge.
        assert_eq!(at(0, 1).text, "");
        assert_eq!(at(0, 1).look, title.look);

        assert_eq!(at(1, 0).text, "1,234.50");
        assert_eq!(at(1, 0).align, HAlign::Right);
        assert_eq!(at(1, 1).text, "2025-01-01");
        assert_eq!(at(1, 2).text, "7");
        assert_eq!(
            (at(1, 3).text.as_str(), at(1, 3).align),
            ("TRUE", HAlign::Center)
        );
        let wrapped = at(2, 0);
        let wl = &g.looks[wrapped.look as usize];
        assert!(wl.wrap);
        assert_eq!((wrapped.align, wl.v), (HAlign::Center, VAlign::Top));
        assert_eq!(at(2, 1).text, "-2.3");
        assert_eq!(at(2, 1).color, Some(Rgb(255, 0, 0)));
        assert_eq!(at(2, 3).text, "#DIV/0!");
        assert_eq!(at(4, 0).text, "0.1");
        assert_eq!(g.font_size, 11.0);
    }

    #[test]
    fn stops_at_the_rows_asked_for() {
        let d = testkit::TempDir::new();
        let rows: String = (1..=500)
            .map(|r| format!(r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="B{r}" t="inlineStr"><is><t>row {r}</t></is></c></row>"#))
            .collect();
        let p = workbook(
            &d,
            &rows,
            r#"<mergeCells count="2"><mergeCell ref="A2:A3"/><mergeCell ref="A400:B401"/></mergeCells>"#,
        );
        let g = read(&p, Some(1), 50, 1).unwrap();
        assert_eq!(g.rows, 50);
        assert_eq!(g.cols, 1);
        assert!(g.total_rows >= 50 && g.more_rows());
        assert_eq!(g.cells.len(), 50);
        assert_eq!(g.cells.last().unwrap().text, "50");
        assert_eq!(g.merges.len(), 1, "only merges in view");
        let more = read(&p, Some(1), 1000, 2).unwrap();
        assert_eq!((more.rows, more.cells.len()), (500, 1000));
        assert!(!more.more_rows());
        assert!(read(&p, Some(9), 10, 10).is_err());
    }

    #[test]
    fn cell_refs() {
        let d = |a: (u32, u32), b: (u32, u32)| Some(calamine::Dimensions { start: a, end: b });
        assert_eq!(parse_ref("A1:B1"), d((0, 0), (0, 1)));
        assert_eq!(parse_ref("$AA$10:AB12"), d((9, 26), (11, 27)));
        assert_eq!(parse_ref("C3"), d((2, 2), (2, 2)));
        assert_eq!(parse_ref("A0:B1"), None);
        assert_eq!(parse_ref("1:2"), None);
    }

    #[test]
    fn widths_in_pixels() {
        assert_eq!(width_px(0.0, 7.0), 0.0);
        // Excel's 8.43 at Calibri 11 is 64 px.
        assert!(
            (width_px(8.43, 7.0) - 64.0).abs() < 0.5,
            "{}",
            width_px(8.43, 7.0)
        );
    }

    #[test]
    fn format_colours() {
        assert_eq!(format_color("0.0;[Red]-0.0", -1.0), Some(Rgb(255, 0, 0)));
        assert_eq!(format_color("0.0;[Red]-0.0", 1.0), None);
        assert_eq!(
            format_color("[Blue]0;[Red]0;[Color10]0", 0.0),
            Some(Rgb(0, 128, 0))
        );
        assert_eq!(format_color("[>100]0;0", 200.0), None);
        assert_eq!(format_color("0.00", 1.0), None);
    }

    /// An .ods whose one sheet holds the rows `rows`.
    fn ods(p: &Path, rows: &str) {
        let content = format!(
            r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:spreadsheet><table:table table:name="S">{rows}</table:table></office:spreadsheet></office:body></office:document-content>"#
        );
        let manifest = r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#;
        testfiles::zip(
            p,
            &[
                ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
                ("META-INF/manifest.xml", manifest),
                ("content.xml", &content),
            ],
        );
    }

    #[test]
    fn ods_values() {
        let d = testkit::TempDir::new();
        let p = d.join("a.ods");
        ods(
            &p,
            r#"<table:table-row><table:table-cell office:value-type="string"><text:p>name</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="2.5"><text:p>2.5</text:p></table:table-cell></table:table-row>"#,
        );
        let g = read(&p, None, 10, 10).unwrap();
        assert_eq!(g.sheets, ["S"]);
        assert_eq!(
            g.cells.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["name", "2.5"]
        );
        assert_eq!(g.cells[1].align, HAlign::Right);
    }

    #[test]
    fn an_ods_that_repeats_a_cell_over_a_whole_sheet_is_refused() {
        let d = testkit::TempDir::new();
        let p = d.join("a.ods");
        let row = |rows: u32, cols: u32| {
            format!(
                r#"<table:table-row table:number-rows-repeated="{rows}"><table:table-cell table:number-columns-repeated="{cols}" office:value-type="float" office:value="1"/></table:table-row>"#
            )
        };
        ods(&p, &row(5000, 16_384));
        assert!(matches!(read(&p, None, 10, 10), Err(Error::TooBig)));
        // Empty cells to the end of the sheet, as LibreOffice writes them, are not counted.
        let empty = r#"<table:table-row table:number-rows-repeated="1048570"><table:table-cell table:number-columns-repeated="16384"/></table:table-row>"#;
        ods(&p, &format!("{}{empty}", row(5, 3)));
        let g = read(&p, None, 10, 10).unwrap();
        assert_eq!((g.rows, g.cols, g.cells.len()), (5, 3, 15));
    }

    #[test]
    fn a_part_past_the_cap_is_cut_there() {
        let d = testkit::TempDir::new();
        let pad = format!("<!--{}-->", " ".repeat(MAX_INFLATE as usize));
        // A sheet shows the rows before the cut, and is too big where they are past it, or a
        // part read whole is.
        let p = workbook(&d, &format!("{DATA}{pad}"), "");
        let g = read(&p, None, 2, 4).unwrap();
        assert_eq!((g.rows, g.cells.len()), (2, 6));
        let p = workbook(&d, &format!("{pad}{DATA}"), "");
        assert!(matches!(read(&p, None, 2, 4), Err(Error::TooBig)));
        let rels = r#"<Relationships xmlns="r"><Relationship Id="1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl\Book.xml"/></Relationships>"#;
        let less = &pad[..17 << 20];
        for (name, text) in [
            ("xl/sharedStrings.xml", &pad[..]),
            ("xl/Book.xml", &pad),
            ("xl/styles.xml", less),
        ] {
            testfiles::zip(&p, &[("_rels/.rels", rels), (name, text)]);
            assert!(matches!(read(&p, None, 2, 4), Err(Error::TooBig)), "{name}");
        }
    }

    #[test]
    fn a_cell_named_again_and_again_counts_only_as_often_as_fits() {
        let d = testkit::TempDir::new();
        let cells = r#"<c r="A1"><v>1</v></c>"#.repeat(1000);
        let p = workbook(&d, &format!(r#"<row r="1">{cells}</row>"#), "");
        assert_eq!(read(&p, None, 10, 10).unwrap().cells.len(), 100);
    }

    #[test]
    fn a_long_text_is_let_go_of() {
        let (text, ..) = show(&Data::String("x".repeat(1 << 20)), None);
        assert_eq!(
            (text.len(), text.capacity()),
            (MAX_CELL_TEXT, MAX_CELL_TEXT)
        );
    }

    #[test]
    fn junk_is_an_error() {
        let d = testkit::TempDir::new();
        let p = d.join("x.xlsx");
        std::fs::write(&p, b"not a workbook").unwrap();
        assert!(read(&p, None, 10, 10).is_err());
        testfiles::zip(&p, &[("hello.txt", "hi")]);
        assert!(read(&p, None, 10, 10).is_err());
    }
}
