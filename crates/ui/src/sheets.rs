//! Spreadsheets for the preview pane: a workbook's grid (read by `dizzy_preview::sheet`) or a
//! CSV file, laid out for `sheetgrid` on the preview worker.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;

use dizzy_preview::sheet::{self, Grid, HAlign, Line, VAlign};
use dizzy_preview::Rgb;
use iced::advanced::text::Alignment;
use iced::alignment::Vertical;
use iced::font::{Style, Weight};
use iced::Color;

use crate::sheetgrid::{col_name, Drawn, Edge, Look, Placed, PX_PER_PT};

/// Columns read at most: the pane shows a handful, and scrolls sideways through the rest.
pub const MAX_COLS: u32 = 60;
/// A small sheet is drawn out to at least this many columns and rows, as a spreadsheet shows
/// empty cells past the data (and text has somewhere to run on into).
const MIN_COLS: u32 = 12;
const MIN_ROWS: u32 = 40;
/// Empty columns a cell's text may run on into.
const MAX_SPILL: u32 = 16;
/// Lines a wrapped cell may make its row grow to.
const MAX_WRAP_LINES: f32 = 4.0;
/// Excel's pixels at 100% are shown at this scale (its 11 pt is our `11 * PX_PER_PT` px).
const SCALE: f32 = PX_PER_PT * 0.75;
/// Excel's digit width for Calibri 11 at 100%, which column widths count in.
const DIGIT_PX: f32 = 7.0;
/// Plex Sans runs about this much wider than Calibri, the font column widths assume.
const WIDER_FONT: f32 = 1.12;

/// A sheet ready to draw, with the workbook's tabs.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    pub drawn: Drawn,
    /// The workbook's sheet names, and which one this is; empty for a CSV file.
    pub tabs: Vec<String>,
    pub tab: usize,
    /// Rows the sheet has; `None` for a CSV file read only in part, which does not say.
    pub total_rows: Option<u32>,
    pub total_cols: u32,
    /// Rows and columns read (the grid may draw empty ones past them).
    pub rows: u32,
    pub cols: u32,
}

/// Whether the name says a workbook or a CSV file.
pub fn is_workbook(path: &Path) -> bool {
    matches!(dizzy_preview::kind(path), Some(dizzy_preview::Kind::Sheet))
}

pub fn is_csv(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "csv" | "tsv" | "tab"))
}

/// The first `rows` rows of sheet `tab` (`None`: the first visible one), and whether there are
/// more.
pub fn workbook(
    path: &Path,
    tab: Option<usize>,
    rows: usize,
) -> dizzy_preview::Result<(Sheet, bool)> {
    let g = sheet::read(path, tab, rows as u32, MAX_COLS)?;
    let more = g.more_rows();
    Ok((
        Sheet {
            drawn: lay_out(&g),
            tabs: g.sheets.clone(),
            tab: g.sheet,
            total_rows: Some(g.total_rows),
            total_cols: g.total_cols,
            rows: g.rows,
            cols: g.cols,
        },
        more,
    ))
}

fn color(c: Rgb) -> Color {
    Color::from_rgb8(c.0, c.1, c.2)
}

fn look_of(l: &sheet::Look, default_pt: f32) -> Look {
    let mono = l.font.as_deref().is_some_and(|f| {
        let f = f.to_ascii_lowercase();
        ["mono", "courier", "consolas", "menlo", "lucida console"]
            .iter()
            .any(|m| f.contains(m))
    });
    let mut font = if mono { crate::MONO } else { crate::sans() };
    if l.bold {
        font.weight = Weight::Bold;
    }
    if l.italic {
        font.style = Style::Italic;
    }
    let edge = |e: &sheet::Edge| {
        (e.line != Line::None).then(|| Edge {
            color: e.color.map(color),
            width: e.line.width().min(2.0),
            double: e.line == Line::Double,
        })
    };
    Look {
        font,
        size: l.size.unwrap_or(default_pt).clamp(4.0, 40.0) * PX_PER_PT,
        ink: l.color.map(color),
        fill: l.fill.map(color),
        edges: [edge(&l.top), edge(&l.right), edge(&l.bottom), edge(&l.left)],
        align_y: match l.v {
            VAlign::Top => Vertical::Top,
            VAlign::Center => Vertical::Center,
            VAlign::Bottom => Vertical::Bottom,
        },
        indent: f32::from(l.indent) * 3.0 * DIGIT_PX * SCALE,
        wrap: l.wrap,
        underline: l.underline,
        strike: l.strike,
    }
}

fn align(h: HAlign) -> Alignment {
    match h {
        HAlign::Center => Alignment::Center,
        HAlign::Right => Alignment::Right,
        HAlign::General | HAlign::Left | HAlign::Fill => Alignment::Left,
    }
}

/// A row's height for text of `pt` points.
fn row_px(pt: f32) -> f32 {
    (pt * 15.0 / crate::sheetgrid::DEFAULT_PT * PX_PER_PT)
        .round()
        .max(12.0)
}

/// Lay a workbook's grid out: offsets, merged cells, and room for text to run on.
pub fn lay_out(g: &Grid) -> Drawn {
    let looks: Vec<Look> = if g.looks.is_empty() {
        vec![Look::default()]
    } else {
        g.looks.iter().map(|l| look_of(l, g.font_size)).collect()
    };
    let (all_cols, all_rows) = (g.cols.max(MIN_COLS), g.rows.max(MIN_ROWS));
    let cols = all_cols as usize;
    let rows = all_rows as usize;
    let mut xs = Vec::with_capacity(cols + 1);
    let mut x = 0.0;
    xs.push(x);
    for c in 0..cols {
        let chars = g.widths.get(c).copied().unwrap_or(sheet::DEFAULT_WIDTH);
        x += (sheet::width_px(chars, DIGIT_PX) * SCALE * WIDER_FONT).round();
        xs.push(x);
    }
    let widths: Vec<f32> = xs.windows(2).map(|w| w[1] - w[0]).collect();

    // Merged ranges, clipped to what was read; cells inside one (bar its first) are hidden.
    let merges: Vec<(u32, u32, u32, u32)> = g
        .merges
        .iter()
        .filter(|m| m.row < g.rows && m.col < g.cols)
        .map(|m| {
            (
                m.row,
                m.col,
                m.last_row.min(g.rows.saturating_sub(1)) - m.row + 1,
                m.last_col.min(g.cols.saturating_sub(1)) - m.col + 1,
            )
        })
        .collect();
    let mut covered = HashSet::new();
    for &(r, c, h, w) in &merges {
        for rr in r..r + h {
            for cc in c..c + w {
                covered.insert((rr, cc));
            }
        }
    }
    let mut taken: HashSet<(u32, u32)> = covered.clone();
    for cell in &g.cells {
        if !cell.text.is_empty() {
            taken.insert((cell.row, cell.col));
        }
    }

    let default_pt = g.font_size;
    let mut heights = vec![row_px(default_pt); rows];
    let mut cells = Vec::with_capacity(g.cells.len() + merges.len());
    let mut anchored = HashSet::new();
    for cell in &g.cells {
        if cell.row >= g.rows || cell.col >= g.cols {
            continue;
        }
        let merge = merges
            .iter()
            .find(|m| m.0 == cell.row && m.1 == cell.col)
            .copied();
        if merge.is_none() && covered.contains(&(cell.row, cell.col)) {
            continue;
        }
        let (span_r, span_c) = merge.map_or((1, 1), |m| (m.2, m.3));
        if merge.is_some() {
            anchored.insert((cell.row, cell.col));
        }
        let li = (cell.look as usize).min(looks.len() - 1);
        let look = &looks[li];
        let src = g.looks.get(li);
        let align_x = align(cell.align);
        // Taller rows for bigger text, and for wrapped text up to a few lines.
        let r = cell.row as usize;
        let mut h = row_px(look.size / PX_PER_PT);
        if look.wrap && span_r == 1 && !cell.text.is_empty() {
            let w: f32 = (cell.col..cell.col + span_c)
                .map(|c| widths[c as usize])
                .sum();
            let chars = cell.text.chars().count() as f32 * look.size * 0.56;
            let lines = (chars / (w - 6.0).max(8.0))
                .ceil()
                .clamp(1.0, MAX_WRAP_LINES)
                + cell.text.matches('\n').count() as f32;
            h *= lines.min(MAX_WRAP_LINES);
        }
        if span_r == 1 && h > heights[r] {
            heights[r] = h;
        }
        // Text runs on into empty neighbours unless it wraps, is merged, or is a number
        // (General puts numbers right: those show whole or not at all in Excel).
        let general_number =
            src.is_some_and(|l| l.h == HAlign::General) && align_x != Alignment::Left;
        let runs = !look.wrap && merge.is_none() && !cell.text.is_empty() && !general_number;
        let free = |c: u32| !taken.contains(&(cell.row, c));
        let mut spill_right = 0;
        let mut spill_left = 0;
        if runs && align_x != Alignment::Right {
            while spill_right < MAX_SPILL
                && cell.col + spill_right + 1 < all_cols
                && free(cell.col + spill_right + 1)
            {
                spill_right += 1;
            }
        }
        if runs && align_x != Alignment::Left {
            while spill_left < MAX_SPILL && spill_left < cell.col && free(cell.col - spill_left - 1)
            {
                spill_left += 1;
            }
        }
        let shown = crate::data::shown_lines(&cell.text);
        cells.push(Placed {
            row: cell.row,
            col: cell.col,
            rows: span_r,
            cols: span_c,
            text: shown.to_string(),
            own: matches!(shown, Cow::Owned(_)).then(|| cell.text.as_str().into()),
            look: li as u32,
            align_x,
            ink: cell.color.map(color),
            spill_right,
            spill_left,
        });
    }
    // A merged range with no cell at its start still hides the lines inside it.
    for &(r, c, h, w) in &merges {
        if !anchored.contains(&(r, c)) {
            cells.push(Placed {
                row: r,
                col: c,
                rows: h,
                cols: w,
                text: String::new(),
                own: None,
                look: 0,
                align_x: Alignment::Left,
                ink: None,
                spill_right: 0,
                spill_left: 0,
            });
        }
    }
    cells.sort_by_key(|p| (p.row, p.col));
    let tall = (0..).zip(&cells).filter(|(_, p)| p.rows > 1);
    let tall = tall.map(|(i, _)| i).collect();
    let merged = (0..).zip(&cells).filter(|(_, p)| p.rows > 1 || p.cols > 1);
    let merged = merged.map(|(i, _)| i).collect();

    let mut ys = Vec::with_capacity(rows + 1);
    let mut y = 0.0;
    ys.push(y);
    for h in heights {
        y += h;
        ys.push(y);
    }
    Drawn {
        xs,
        ys,
        col_names: (0..all_cols).map(col_name).collect(),
        row_names: (1..=all_rows).map(|r| r.to_string()).collect(),
        cells,
        tall,
        merged,
        looks,
    }
}

/// The first `rows` records of a CSV (or tab-separated) file, and whether it goes on.
pub fn csv(path: &Path, rows: usize) -> Option<(Sheet, bool)> {
    let (text, cut) = crate::preview::read_text(path, rows)?;
    let tab = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| !e.eq_ignore_ascii_case("csv"));
    let sep = if tab { b'\t' } else { sniff(&text) };
    let mut records = parse(&text, sep, rows + 1);
    let more = cut || records.len() > rows;
    records.truncate(rows);
    if records.is_empty() {
        return None;
    }
    let cols = records
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .min(MAX_COLS as usize);
    let mut g = Grid {
        rows: records.len() as u32,
        cols: cols as u32,
        total_rows: records.len() as u32,
        total_cols: cols as u32,
        font_size: crate::sheetgrid::DEFAULT_PT,
        looks: vec![sheet::Look::default()],
        ..Grid::default()
    };
    let mut chars = vec![0usize; cols];
    for (r, rec) in records.iter().enumerate() {
        for (c, field) in rec.iter().enumerate().take(cols) {
            if field.is_empty() {
                continue;
            }
            let field: String = field.chars().take(sheet::MAX_CELL_TEXT).collect();
            chars[c] = chars[c].max(field.chars().count());
            let number = field.trim().replace(',', "").parse::<f64>().is_ok();
            g.cells.push(sheet::Cell {
                row: r as u32,
                col: c as u32,
                text: field,
                look: 0,
                align: if number { HAlign::Right } else { HAlign::Left },
                color: None,
            });
        }
    }
    // Columns as wide as their longest value, within reason, as Excel's double-click fit.
    g.widths = chars
        .iter()
        .map(|&n| (n as f32 + 1.0).clamp(sheet::DEFAULT_WIDTH, 40.0))
        .collect();
    Some((
        Sheet {
            drawn: lay_out(&g),
            tabs: Vec::new(),
            tab: 0,
            total_rows: (!more).then_some(g.rows),
            total_cols: cols as u32,
            rows: g.rows,
            cols: g.cols,
        },
        more,
    ))
}

/// The separator a CSV file uses: the one of `,` `;` `\t` `|` seen most on its first lines
/// outside quotes (`;` is common where the decimal mark is a comma).
fn sniff(text: &str) -> u8 {
    let mut counts = [0usize; 4];
    let seps = *b",;\t|";
    let mut quoted = false;
    let mut lines = 0;
    for &b in text.as_bytes() {
        match b {
            b'"' => quoted = !quoted,
            b'\n' if !quoted => {
                lines += 1;
                if lines == 5 {
                    break;
                }
            }
            _ if !quoted => {
                if let Some(i) = seps.iter().position(|&s| s == b) {
                    counts[i] += 1;
                }
            }
            _ => {}
        }
    }
    let best = (0..4).max_by_key(|&i| (counts[i], 4 - i)).unwrap_or(0);
    seps[best]
}

/// Records of RFC 4180 CSV: quoted fields may hold separators, doubled quotes and line breaks.
fn parse(text: &str, sep: u8, most: usize) -> Vec<Vec<String>> {
    let sep = sep as char;
    let mut out = Vec::new();
    let mut rec = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            match ch {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                _ => field.push(ch),
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() => quoted = true,
            c if c == sep => rec.push(std::mem::take(&mut field)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                rec.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut rec));
                if out.len() >= most {
                    return out;
                }
            }
            _ => field.push(ch),
        }
    }
    if !field.is_empty() || !rec.is_empty() {
        rec.push(field);
        out.push(rec);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dizzy_preview::sheet::{Cell, Merge};

    fn cell(row: u32, col: u32, text: &str, align: HAlign) -> Cell {
        Cell {
            row,
            col,
            text: text.into(),
            look: 0,
            align,
            color: None,
        }
    }

    #[test]
    fn csv_records_keep_quotes_and_line_breaks() {
        let t = "a,\"b,c\",\"say \"\"hi\"\"\"\r\n1,\"two\nlines\",3\n";
        let r = parse(t, b',', 10);
        assert_eq!(r[0], ["a", "b,c", "say \"hi\""]);
        assert_eq!(r[1], ["1", "two\nlines", "3"]);
        assert_eq!(r.len(), 2);
        assert_eq!(parse("x\ny\nz\n", b',', 2).len(), 2);
    }

    #[test]
    fn the_separator_is_sniffed() {
        assert_eq!(sniff("a;b;c\n1,5;2;3\n"), b';');
        assert_eq!(sniff("a,b,c\n1,2,3\n"), b',');
        assert_eq!(sniff("a\tb\n\"x,y,z\"\t1\n"), b'\t');
    }

    #[test]
    fn merges_hide_what_they_cover_and_text_runs_on() {
        let g = Grid {
            sheets: vec!["S".into()],
            sheet: 0,
            rows: 3,
            cols: 4,
            total_rows: 3,
            total_cols: 4,
            widths: vec![8.43; 4],
            cells: vec![
                cell(0, 0, "Title", HAlign::Center),
                cell(0, 1, "", HAlign::Left),
                cell(1, 0, "a long note", HAlign::Left),
                cell(1, 2, "x", HAlign::Left),
                cell(2, 3, "12", HAlign::Right),
            ],
            looks: vec![sheet::Look::default()],
            merges: vec![Merge {
                row: 0,
                col: 0,
                last_row: 0,
                last_col: 2,
            }],
            font_size: 11.0,
        };
        let d = lay_out(&g);
        // Drawn out past the data, as a spreadsheet shows empty cells.
        assert_eq!(d.xs.len(), MIN_COLS as usize + 1);
        assert_eq!(d.ys.len(), MIN_ROWS as usize + 1);
        assert_eq!(d.col_names[..4], ["A", "B", "C", "D"]);
        let at = |r, c| d.cells.iter().find(|p| p.row == r && p.col == c);
        let title = at(0, 0).unwrap();
        assert_eq!((title.rows, title.cols), (1, 3));
        assert!(at(0, 1).is_none(), "a merged-over cell is not drawn");
        // Runs into B, stops at C which holds text.
        assert_eq!(at(1, 0).unwrap().spill_right, 1);
        // A General number does not run on.
        assert_eq!(at(2, 3).unwrap().spill_left, 0);
    }

    #[test]
    fn cells_are_copied_as_a_spreadsheet_takes_them() {
        use crate::select::{Pos, Selected};
        let one = |row, col, text: &str| cell(row, col, text, HAlign::Left);
        let g = Grid {
            rows: 5,
            cols: 4,
            cells: vec![
                one(0, 0, "a"),
                one(0, 1, "say \"b\""),
                one(0, 3, "d"),
                one(1, 1, "merged"),
                one(3, 0, "two\nlines"),
                one(3, 3, "end"),
                one(4, 0, "x\r\ny\tz"),
            ],
            // B2 to C3.
            merges: vec![Merge {
                row: 1,
                col: 1,
                last_row: 2,
                last_col: 2,
            }],
            ..Grid::default()
        };
        let d = lay_out(&g);
        let copied = |from: (usize, usize), to: (usize, usize)| {
            let pos = |(row, nth), at| Pos { row, nth, at };
            let (from, to) = (from.min(to), from.max(to));
            d.copied(&Selected::new(pos(from, 0), pos(to, 1)))
        };
        // From any corner to the one across from it.
        let all = "a\t\"say \"\"b\"\"\"\t\td\n\tmerged\n\n\"two\nlines\"\t\t\tend";
        assert_eq!(copied((0, 0), (3, 3)), all);
        assert_eq!(copied((3, 0), (0, 3)), all);
        // One cell is its text alone; of a merged one, any part is all of it.
        assert_eq!(copied((0, 1), (0, 1)), "say \"b\"");
        assert_eq!(copied((3, 0), (3, 0)), "two\nlines");
        assert_eq!(copied((2, 2), (2, 2)), "merged");
        assert_eq!(copied((2, 2), (2, 3)), "merged\n");
        assert_eq!(copied((1, 0), (1, 0)), "");
        // What shows as a sign is copied as what it is.
        assert_eq!(copied((4, 0), (4, 0)), "x\r\ny\tz");
        assert_eq!(copied((4, 0), (4, 1)), "\"x\r\ny\tz\"");
        // Past what the sheet has, as when it was read again shorter.
        assert_eq!(copied((90, 90), (99, 99)), "");
        assert_eq!(Drawn::default().copied(&Selected::default()), "");
    }

    #[test]
    fn a_tall_merged_cell_shows_as_far_as_it_reaches() {
        let g = Grid {
            sheets: vec!["S".into()],
            sheet: 0,
            rows: 200,
            cols: 2,
            total_rows: 200,
            total_cols: 2,
            widths: vec![8.43; 2],
            cells: (0..200)
                .map(|r| cell(r, u32::from(r != 0), "x", HAlign::Left))
                .collect(),
            looks: vec![sheet::Look::default()],
            merges: vec![Merge {
                row: 0,
                col: 0,
                last_row: 99,
                last_col: 0,
            }],
            font_size: 11.0,
        };
        let d = lay_out(&g);
        let rows = |r0, r1| d.in_rows(r0, r1).map(|p| p.row).collect::<Vec<_>>();
        assert_eq!(rows(0, 3), [0, 1, 2]);
        assert_eq!(rows(98, 101), [0, 98, 99, 100]);
        assert_eq!(rows(100, 102), [100, 101]);
    }

    #[test]
    fn csv_files_lay_out_numbers_to_the_right() {
        let d = testkit::TempDir::new();
        let f = d.join("a.csv");
        let body: String = std::iter::once("name;amount\n".to_string())
            .chain((0..300).map(|i| format!("row {i};{i}\n")))
            .collect();
        std::fs::write(&f, body).unwrap();
        let (s, more) = csv(&f, 200).unwrap();
        assert!(more);
        assert_eq!((s.rows, s.cols, s.total_rows), (200, 2, None));
        assert_eq!(s.drawn.ys.len(), 201);
        let n = s
            .drawn
            .cells
            .iter()
            .find(|p| p.row == 1 && p.col == 1)
            .unwrap();
        assert_eq!(n.text, "0");
        assert_eq!(n.align_x, Alignment::Right);
        let (all, more) = csv(&f, 800).unwrap();
        assert!(!more);
        assert_eq!(all.total_rows, Some(301));
        assert_eq!(all.drawn.ys.len(), 302);
    }
}
