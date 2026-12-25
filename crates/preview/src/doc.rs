//! The text of word-processor documents and slide decks: Word (.docx), OpenDocument text and
//! presentations (.odt, .odp) and PowerPoint (.pptx). Headings, list items, table rows and
//! bold/italic/underline runs are kept so the pane can show the document's shape; pictures,
//! fields, comments and deleted text are not.
//!
//! Measured 2026-12-05: a docx's text in 0.08 ms. All of these are zips of XML; each part is
//! inflated to at most [`crate::MAX_INFLATE`] bytes and parsing stops at the asked-for length.

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::Path;

use filetext::office;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

use crate::xml::{attr, broken, on, part};
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Docx,
    Pptx,
    Odt,
    Odp,
}

impl Format {
    pub fn from_ext(ext: &str) -> Option<Self> {
        Some(match ext {
            "docx" | "docm" | "dotx" | "dotm" => Format::Docx,
            "pptx" | "pptm" | "ppsx" | "potx" => Format::Pptx,
            "odt" | "ott" => Format::Odt,
            "odp" | "otp" => Format::Odp,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Level 1 is the biggest; a document's or slide's title is level 1.
    Heading(u8),
    Paragraph,
    /// Nesting level, from 0.
    ListItem(u8),
    /// One row of a table; cells are separated by a `\t` run.
    TableRow,
    /// Where slide `n` (from 1) starts; holds no runs.
    Slide(u32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    pub runs: Vec<Run>,
}

impl Block {
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    /// Stopped at the asked-for number of characters.
    pub cut_short: bool,
}

impl Document {
    /// The text with blocks on their own lines, for tests and plain views.
    pub fn plain(&self) -> String {
        let mut s = String::new();
        for b in &self.blocks {
            match b.kind {
                Kind::Slide(n) => s.push_str(&format!("--- slide {n}\n")),
                Kind::Heading(l) => {
                    s.push_str(&format!("{} {}\n", "#".repeat(l as usize), b.text()))
                }
                Kind::ListItem(l) => {
                    s.push_str(&format!("{}- {}\n", "  ".repeat(l as usize), b.text()))
                }
                _ => {
                    s.push_str(&b.text());
                    s.push('\n');
                }
            }
        }
        s
    }
}

/// The document's blocks, stopping once about `max_chars` characters of text are in.
pub fn read(path: &Path, format: Format, max_chars: usize) -> Result<Document> {
    crate::guarded(|| {
        let len = crate::file_len(path)?;
        if len > crate::MAX_FILE {
            return Err(Error::TooBig);
        }
        let f = std::io::BufReader::new(std::fs::File::open(path)?);
        let mut z = zip::ZipArchive::new(f)?;
        let mut out = Builder::new(max_chars);
        match format {
            Format::Docx => docx(&mut z, &mut out)?,
            Format::Pptx => pptx(&mut z, &mut out)?,
            Format::Odt | Format::Odp => odf(&mut z, &mut out)?,
        }
        Ok(out.finish())
    })
}

/// Collects blocks and runs, merging neighbouring runs that look the same, and counts
/// characters against the budget.
struct Builder {
    doc: Document,
    open: Option<Block>,
    left: usize,
}

impl Builder {
    fn new(max_chars: usize) -> Self {
        Builder {
            doc: Document::default(),
            open: None,
            left: max_chars,
        }
    }

    fn full(&self) -> bool {
        self.doc.cut_short
    }

    fn start(&mut self, kind: Kind) {
        self.end();
        self.open = Some(Block {
            kind,
            runs: Vec::new(),
        });
    }

    fn set_kind(&mut self, kind: Kind) {
        if let Some(b) = &mut self.open {
            b.kind = kind;
        }
    }

    fn marker(&mut self, kind: Kind) {
        self.end();
        if !self.full() {
            self.doc.blocks.push(Block {
                kind,
                runs: Vec::new(),
            });
        }
    }

    fn text(&mut self, text: &str, look: &Run) {
        if text.is_empty() || self.full() {
            return;
        }
        let b = self.open.get_or_insert_with(|| Block {
            kind: Kind::Paragraph,
            runs: Vec::new(),
        });
        let n = text.chars().count();
        let text = if n > self.left {
            self.doc.cut_short = true;
            let cut = text
                .char_indices()
                .nth(self.left)
                .map_or(text.len(), |(i, _)| i);
            &text[..cut]
        } else {
            text
        };
        self.left = self.left.saturating_sub(n);
        match b.runs.last_mut() {
            Some(r)
                if (r.bold, r.italic, r.underline) == (look.bold, look.italic, look.underline) =>
            {
                r.text.push_str(text)
            }
            _ => b.runs.push(Run {
                text: text.to_string(),
                ..look.clone()
            }),
        }
    }

    /// Closes the open block; one with no visible text is dropped.
    fn end(&mut self) {
        if let Some(b) = self.open.take() {
            if b.runs.iter().any(|r| !r.text.trim().is_empty()) {
                self.doc.blocks.push(b);
            }
        }
    }

    fn finish(mut self) -> Document {
        self.end();
        self.doc
    }
}

fn local(e: &BytesStart<'_>) -> String {
    e.local_name().as_ref().to_string()
}

fn unescape(t: &quick_xml::events::BytesText<'_>) -> String {
    t.xml10_content().into_owned()
}

// ---- Word ----

/// What each paragraph style makes a paragraph, from styles.xml: a style named "heading N" or
/// "Title", or one with an outline level, is a heading even when its id is localized
/// ("berschrift1"); one named "List Bullet N" or "List Number N", or one that carries numbering,
/// is a list item.
fn docx_styles(xml: &[u8]) -> HashMap<String, Kind> {
    let mut out = HashMap::new();
    let mut r = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut id: Option<String> = None;
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if e.local_name().as_ref() == "style" {
                    id = attr(&e, "styleId");
                    buf.clear();
                    continue;
                }
                let Some(i) = id.clone() else {
                    buf.clear();
                    continue;
                };
                match e.local_name().as_ref() {
                    "name" => {
                        let n = attr(&e, "val").unwrap_or_default().to_ascii_lowercase();
                        let kind = if n == "title" {
                            Some(Kind::Heading(1))
                        } else if let Some(d) = n.strip_prefix("heading ") {
                            d.parse::<u8>().ok().map(|l| Kind::Heading(l.clamp(1, 6)))
                        } else if let Some(rest) = n
                            .strip_prefix("list bullet")
                            .or_else(|| n.strip_prefix("list number"))
                        {
                            let l = rest.trim().parse::<u8>().unwrap_or(1);
                            Some(Kind::ListItem(l.saturating_sub(1).min(8)))
                        } else {
                            None
                        };
                        if let Some(k) = kind {
                            out.insert(i, k);
                        }
                    }
                    "outlineLvl" => {
                        if let Some(l) = attr(&e, "val")
                            .and_then(|v| v.parse::<u8>().ok())
                            .filter(|l| *l < 9)
                        {
                            out.entry(i).or_insert(Kind::Heading((l + 1).min(6)));
                        }
                    }
                    "numPr" => {
                        out.entry(i).or_insert(Kind::ListItem(0));
                    }
                    "ilvl" => {
                        if let Some(l) = attr(&e, "val").and_then(|v| v.parse::<u8>().ok()) {
                            if matches!(out.get(&i), None | Some(Kind::ListItem(_))) {
                                out.insert(i, Kind::ListItem(l.min(8)));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == "style" => id = None,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

fn docx<R: Read + Seek>(z: &mut zip::ZipArchive<R>, out: &mut Builder) -> Result<()> {
    let styles = part(z, "word/styles.xml")?
        .map(|x| docx_styles(&x))
        .unwrap_or_default();
    let body = part(z, "word/document.xml")?.ok_or_else(|| broken("no word/document.xml"))?;
    let mut r = Reader::from_reader(&body[..]);
    let mut buf = Vec::new();
    let mut look = Run::default();
    let mut in_rpr = false;
    let mut in_run = false;
    let mut in_t = false;
    // Inside a table row: its paragraphs all go into one TableRow block.
    let mut row_depth = 0u32;
    let mut cells_in_row = 0u32;
    while !out.full() {
        let ev = r.read_event_into(&mut buf).map_err(broken)?;
        match ev {
            Event::Start(ref e) if is_fallback(e) => {
                r.read_to_end(e.name()).map_err(broken)?;
            }
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(ev, Event::Empty(_));
                match local(e).as_str() {
                    "tr" if !empty => {
                        row_depth += 1;
                        cells_in_row = 0;
                        out.start(Kind::TableRow);
                    }
                    "tc" if row_depth > 0 => {
                        if cells_in_row > 0 {
                            out.text("\t", &Run::default());
                        }
                        cells_in_row += 1;
                    }
                    "p" if row_depth == 0 => out.start(Kind::Paragraph),
                    "p" => {
                        if let Some(b) = &out.open {
                            if b.runs.last().is_some_and(|r| !r.text.ends_with('\t')) {
                                out.text(" ", &Run::default());
                            }
                        }
                    }
                    "pStyle" if row_depth == 0 => {
                        let v = attr(e, "val").unwrap_or_default();
                        if let Some(k) = styles
                            .get(&v)
                            .cloned()
                            .or_else(|| builtin_heading(&v).map(Kind::Heading))
                        {
                            out.set_kind(k);
                        }
                    }
                    "outlineLvl" if row_depth == 0 => {
                        if let Some(l) = attr(e, "val")
                            .and_then(|v| v.parse::<u8>().ok())
                            .filter(|l| *l < 9)
                        {
                            out.set_kind(Kind::Heading((l + 1).min(6)));
                        }
                    }
                    "ilvl" if row_depth == 0 => {
                        let l = attr(e, "val")
                            .and_then(|v| v.parse::<u8>().ok())
                            .unwrap_or(0);
                        if out
                            .open
                            .as_ref()
                            .is_some_and(|b| matches!(b.kind, Kind::Paragraph | Kind::ListItem(_)))
                        {
                            out.set_kind(Kind::ListItem(l.min(8)));
                        }
                    }
                    "numPr" if row_depth == 0 => {
                        if out.open.as_ref().is_some_and(|b| b.kind == Kind::Paragraph) {
                            out.set_kind(Kind::ListItem(0));
                        }
                    }
                    "r" if !empty => {
                        look = Run::default();
                        in_run = true;
                    }
                    "rPr" if !empty => in_rpr = true,
                    "b" if in_rpr => look.bold = on(e),
                    "i" if in_rpr => look.italic = on(e),
                    "u" if in_rpr => look.underline = attr(e, "val").is_none_or(|v| v != "none"),
                    "t" if !empty => in_t = true,
                    "tab" if in_run && !in_rpr => out.text("\t", &look),
                    "br" | "cr" if in_run => out.text("\n", &look),
                    "noBreakHyphen" if in_run => out.text("-", &look),
                    _ => {}
                }
            }
            Event::Text(ref t) if in_t => out.text(&unescape(t), &look),
            Event::GeneralRef(ref g) if in_t => {
                if let Some(c) = office::entity(g) {
                    out.text(&c, &look);
                }
            }
            Event::End(ref e) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "r" => in_run = false,
                "rPr" => in_rpr = false,
                "p" if row_depth == 0 => out.end(),
                "tr" => {
                    row_depth = row_depth.saturating_sub(1);
                    out.end();
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

/// Whether this is `mc:Fallback`, which repeats the content of the `mc:Choice` before it (a text
/// box, say) for readers older than what that uses.
fn is_fallback(e: &BytesStart<'_>) -> bool {
    e.local_name().as_ref() == "Fallback"
}

/// Word's built-in heading style ids, for documents without a styles part.
fn builtin_heading(id: &str) -> Option<u8> {
    if id == "Title" {
        return Some(1);
    }
    id.strip_prefix("Heading")
        .and_then(|d| d.parse::<u8>().ok())
        .map(|l| l.clamp(1, 6))
}

// ---- PowerPoint ----

/// The slides' part names in show order.
fn pptx_slides<R: Read + Seek>(z: &mut zip::ZipArchive<R>) -> Result<Vec<String>> {
    let links = part(z, "ppt/_rels/presentation.xml.rels")?.unwrap_or_default();
    let presentation = part(z, "ppt/presentation.xml")?.unwrap_or_default();
    let names = z.file_names().filter_map(|n| n.ok());
    Ok(office::slides(&presentation, &links, names))
}

fn pptx<R: Read + Seek>(z: &mut zip::ZipArchive<R>, out: &mut Builder) -> Result<()> {
    let slides = pptx_slides(z)?;
    if slides.is_empty() {
        return Err(broken("no slides"));
    }
    let mut buf = Vec::new();
    for (n, name) in slides.iter().enumerate() {
        if out.full() {
            break;
        }
        let Some(xml) = part(z, name)? else { continue };
        out.marker(Kind::Slide(n as u32 + 1));
        let mut r = Reader::from_reader(&xml[..]);
        let mut look = Run::default();
        let mut in_t = false;
        let mut title = false;
        let mut row = 0u32;
        let mut cells = 0u32;
        while !out.full() {
            let ev = r.read_event_into(&mut buf).map_err(broken)?;
            match ev {
                Event::Start(ref e) if is_fallback(e) => {
                    r.read_to_end(e.name()).map_err(broken)?;
                }
                Event::Start(ref e) | Event::Empty(ref e) => {
                    let empty = matches!(ev, Event::Empty(_));
                    match local(e).as_str() {
                        "sp" if !empty => title = false,
                        "ph" => {
                            title = matches!(attr(e, "type").as_deref(), Some("title" | "ctrTitle"))
                        }
                        "tr" if !empty => {
                            row += 1;
                            cells = 0;
                            out.start(Kind::TableRow);
                        }
                        "tc" if row > 0 => {
                            if cells > 0 {
                                out.text("\t", &Run::default());
                            }
                            cells += 1;
                        }
                        "p" if !empty && row == 0 => out.start(if title {
                            Kind::Heading(1)
                        } else {
                            Kind::Paragraph
                        }),
                        "pPr" if row == 0 && !title => {
                            if let Some(l) = attr(e, "lvl").and_then(|v| v.parse::<u8>().ok()) {
                                out.set_kind(Kind::ListItem(l.min(8)));
                            }
                        }
                        "r" if !empty => look = Run::default(),
                        "rPr" => {
                            look.bold = attr(e, "b").is_some_and(|v| v == "1" || v == "true");
                            look.italic = attr(e, "i").is_some_and(|v| v == "1" || v == "true");
                            look.underline = attr(e, "u").is_some_and(|v| v != "none");
                        }
                        "t" if !empty => in_t = true,
                        "br" => out.text("\n", &look),
                        _ => {}
                    }
                }
                Event::Text(ref t) if in_t => out.text(&unescape(t), &look),
                Event::GeneralRef(ref g) if in_t => {
                    if let Some(c) = office::entity(g) {
                        out.text(&c, &look);
                    }
                }
                Event::End(ref e) => match e.local_name().as_ref() {
                    "t" => in_t = false,
                    "p" if row == 0 => out.end(),
                    "tr" => {
                        row = row.saturating_sub(1);
                        out.end();
                    }
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
            buf.clear();
        }
        out.end();
    }
    Ok(())
}

// ---- OpenDocument ----

fn odf<R: Read + Seek>(z: &mut zip::ZipArchive<R>, out: &mut Builder) -> Result<()> {
    let xml = part(z, "content.xml")?.ok_or_else(|| broken("no content.xml"))?;
    let mut r = Reader::from_reader(&xml[..]);
    let mut buf = Vec::new();
    let plain = Run::default();
    // Paragraph nesting (a paragraph can hold a note or a frame holding paragraphs): text is
    // taken while at least one is open.
    let mut para = 0u32;
    let mut list = 0u32;
    let mut row = 0u32;
    let mut cells = 0u32;
    let mut skip = 0u32;
    let mut slide = 0u32;
    // Inside a slide's title frame: its paragraphs are the slide's heading.
    let mut title = false;
    while !out.full() {
        let ev = r.read_event_into(&mut buf).map_err(broken)?;
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(ev, Event::Empty(_));
                let name = local(e);
                if skip > 0 {
                    if !empty {
                        skip += 1;
                    }
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "annotation" | "note-citation" | "tracked-changes" if !empty => skip = 1,
                    "page" => {
                        slide += 1;
                        out.marker(Kind::Slide(slide));
                    }
                    "frame" if !empty => title = attr(e, "class").as_deref() == Some("title"),
                    "list" if !empty => list += 1,
                    "table-row" if !empty => {
                        row += 1;
                        cells = 0;
                        out.start(Kind::TableRow);
                    }
                    "table-cell" if row > 0 => {
                        if cells > 0 {
                            out.text("\t", &plain);
                        }
                        cells += 1;
                    }
                    "h" | "p" if row > 0 => {
                        if !empty {
                            para += 1;
                        }
                        if out
                            .open
                            .as_ref()
                            .is_some_and(|b| b.runs.last().is_some_and(|r| !r.text.ends_with('\t')))
                        {
                            out.text(" ", &plain);
                        }
                    }
                    "h" if !empty => {
                        para += 1;
                        let l = attr(e, "outline-level")
                            .and_then(|v| v.parse::<u8>().ok())
                            .unwrap_or(1);
                        out.start(Kind::Heading(l.clamp(1, 6)));
                    }
                    "p" if !empty => {
                        para += 1;
                        out.start(if title {
                            Kind::Heading(1)
                        } else if list > 0 {
                            Kind::ListItem((list - 1).min(8) as u8)
                        } else {
                            Kind::Paragraph
                        });
                    }
                    "s" if para > 0 => {
                        let n = attr(e, "c")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(1)
                            .min(64);
                        out.text(&" ".repeat(n), &plain);
                    }
                    "tab" if para > 0 => out.text("\t", &plain),
                    "line-break" if para > 0 => out.text("\n", &plain),
                    _ => {}
                }
            }
            Event::Text(ref t) if para > 0 && skip == 0 => out.text(&unescape(t), &plain),
            Event::GeneralRef(ref g) if para > 0 && skip == 0 => {
                if let Some(c) = office::entity(g) {
                    out.text(&c, &plain);
                }
            }
            Event::End(ref e) => {
                if skip > 0 {
                    skip -= 1;
                    buf.clear();
                    continue;
                }
                match e.local_name().as_ref() {
                    "h" | "p" => {
                        para = para.saturating_sub(1);
                        if row == 0 && para == 0 {
                            out.end();
                        }
                    }
                    "list" => list = list.saturating_sub(1),
                    "frame" => title = false,
                    "table-row" => {
                        row = row.saturating_sub(1);
                        out.end();
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testfiles;

    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    fn docx_file(d: &Path, body: &str, styles: Option<&str>) -> std::path::PathBuf {
        let p = d.join("a.docx");
        let doc =
            format!(r#"<?xml version="1.0"?><w:document {W}><w:body>{body}</w:body></w:document>"#);
        let mut parts = vec![("word/document.xml", doc.as_str())];
        let st;
        if let Some(s) = styles {
            st = format!(r#"<w:styles {W}>{s}</w:styles>"#);
            parts.push(("word/styles.xml", st.as_str()));
        }
        testfiles::zip(&p, &parts);
        p
    }

    #[test]
    fn docx_shape_and_runs() {
        let d = testkit::TempDir::new();
        let body = r#"
            <w:p><w:pPr><w:pStyle w:val="Kop1"/></w:pPr><w:r><w:t>Report</w:t></w:r></w:p>
            <w:p><w:r><w:t xml:space="preserve">Plain </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>
                 <w:r><w:rPr><w:b w:val="0"/><w:i/></w:rPr><w:t> it&amp;al</w:t></w:r><w:r><w:tab/><w:t>x</w:t><w:br/><w:t>y</w:t></w:r></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="3"/></w:numPr></w:pPr><w:r><w:t>nested</w:t><w:noBreakHyphen/><w:t>item</w:t></w:r></w:p>
            <w:p><w:r><w:delText>gone</w:delText><w:instrText>PAGE</w:instrText></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>c</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>End</w:t></w:r></w:p>"#;
        let styles = r#"<w:style w:styleId="Kop1"><w:name w:val="heading 1"/></w:style>"#;
        let p = docx_file(&d, body, Some(styles));
        let doc = read(&p, Format::Docx, 10_000).unwrap();
        assert_eq!(
            doc.plain(),
            "# Report\nPlain bold it&al\tx\ny\n  - nested-item\na b\tc\n## End\n"
        );
        let runs = &doc.blocks[1].runs;
        assert_eq!(runs.len(), 4, "{runs:?}");
        assert!(
            !runs[0].bold && runs[1].bold && !runs[2].bold && runs[2].italic && !runs[3].italic
        );
        assert_eq!(doc.blocks[3].kind, Kind::TableRow);
        assert!(!doc.cut_short);
    }

    #[test]
    fn a_text_box_is_read_once() {
        let d = testkit::TempDir::new();
        let once = |text: &str| {
            format!(
                r#"<mc:AlternateContent><mc:Choice Requires="wps">{text}</mc:Choice><mc:Fallback>{text}</mc:Fallback></mc:AlternateContent>"#
            )
        };
        let boxed = "<w:txbxContent><w:p><w:r><w:t>Boxed</w:t></w:r></w:p></w:txbxContent>";
        let body = format!(
            "<w:p><w:r>{}</w:r></w:p><w:p><w:r><w:t>After</w:t></w:r></w:p>",
            once(boxed)
        );
        let doc = read(&docx_file(&d, &body, None), Format::Docx, 1000).unwrap();
        assert_eq!(doc.plain(), "Boxed\nAfter\n");

        let p = d.join("a.pptx");
        let shape = "<p:sp><a:p><a:r><a:t>Boxed</a:t></a:r></a:p></p:sp>";
        let slide = format!(r#"<p:sld xmlns:p="p" xmlns:a="a">{}</p:sld>"#, once(shape));
        testfiles::zip(&p, &[("ppt/slides/slide1.xml", &slide)]);
        let doc = read(&p, Format::Pptx, 1000).unwrap();
        assert_eq!(doc.plain().matches("Boxed").count(), 1);
    }

    #[test]
    fn stops_at_the_budget() {
        let d = testkit::TempDir::new();
        let body: String = (0..1000)
            .map(|i| format!("<w:p><w:r><w:t>paragraph {i}</w:t></w:r></w:p>"))
            .collect();
        let p = docx_file(&d, &body, None);
        let doc = read(&p, Format::Docx, 100).unwrap();
        assert!(doc.cut_short);
        let chars: usize = doc.blocks.iter().map(|b| b.text().chars().count()).sum();
        assert_eq!(chars, 100);
        assert!(doc.blocks.len() < 15);
    }

    #[test]
    fn pptx_in_show_order() {
        let d = testkit::TempDir::new();
        let p = d.join("a.pptx");
        let ns = r#"xmlns:p="p" xmlns:a="a" xmlns:r="r""#;
        let slide = |title: &str, body: &str| {
            format!(
                r#"<p:sld {ns}><p:cSld><p:spTree>
                <p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp>
                <p:sp><p:nvSpPr><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:txBody>{body}</p:txBody></p:sp>
                </p:spTree></p:cSld></p:sld>"#
            )
        };
        let s1 = slide(
            "Second file, first shown",
            r#"<a:p><a:r><a:rPr b="1"/><a:t>Bold point</a:t></a:r></a:p><a:p><a:pPr lvl="1"/><a:r><a:t>sub</a:t></a:r></a:p>"#,
        );
        let s2 = slide("Opening", "<a:p><a:r><a:t>hello</a:t></a:r></a:p>");
        let pres = format!(
            r#"<p:presentation {ns}><p:sldIdLst><p:sldId id="256" r:id="rId9"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst></p:presentation>"#
        );
        let rels = r#"<Relationships><Relationship Id="rId2" Target="slides/slide1.xml"/><Relationship Id="rId9" Target="slides/slide2.xml"/></Relationships>"#;
        testfiles::zip(
            &p,
            &[
                ("ppt/presentation.xml", &pres),
                ("ppt/_rels/presentation.xml.rels", rels),
                ("ppt/slides/slide1.xml", &s1),
                ("ppt/slides/slide2.xml", &s2),
            ],
        );
        let doc = read(&p, Format::Pptx, 10_000).unwrap();
        assert_eq!(
            doc.plain(),
            "--- slide 1\n# Opening\nhello\n--- slide 2\n# Second file, first shown\nBold point\n  - sub\n"
        );
        assert!(doc.blocks[5].runs[0].bold);
    }

    #[test]
    fn odt_and_odp() {
        let d = testkit::TempDir::new();
        let ns = r#"xmlns:office="o" xmlns:text="t" xmlns:table="tb" xmlns:draw="d" xmlns:presentation="pr""#;
        let odt = format!(
            r#"<office:document-content {ns}><office:body><office:text>
            <text:h text:outline-level="2">Intro</text:h>
            <text:p>one<text:s text:c="3"/>two<text:tab/>three<text:span>!</text:span><office:annotation><text:p>comment</text:p></office:annotation></text:p>
            <text:list><text:list-item><text:p>item</text:p><text:list><text:list-item><text:p>deeper</text:p></text:list-item></text:list></text:list-item></text:list>
            <table:table><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell><table:table-cell><text:p>b</text:p></table:table-cell></table:table-row></table:table>
            </office:text></office:body></office:document-content>"#
        );
        let p = d.join("a.odt");
        testfiles::zip(&p, &[("content.xml", &odt)]);
        let doc = read(&p, Format::Odt, 10_000).unwrap();
        assert_eq!(
            doc.plain(),
            "## Intro\none   two\tthree!\n- item\n  - deeper\na\tb\n"
        );

        let odp = format!(
            r#"<office:document-content {ns}><office:body><office:presentation>
            <draw:page><draw:frame presentation:class="title"><draw:text-box><text:p>Title one</text:p></draw:text-box></draw:frame></draw:page>
            <draw:page><draw:frame><draw:text-box><text:p>Two</text:p></draw:text-box></draw:frame></draw:page>
            </office:presentation></office:body></office:document-content>"#
        );
        let p = d.join("a.odp");
        testfiles::zip(&p, &[("content.xml", &odp)]);
        let doc = read(&p, Format::Odp, 10_000).unwrap();
        assert_eq!(doc.plain(), "--- slide 1\n# Title one\n--- slide 2\nTwo\n");
    }

    #[test]
    fn not_a_document() {
        let d = testkit::TempDir::new();
        let p = d.join("x.docx");
        testfiles::zip(&p, &[("hello.txt", "hi")]);
        assert!(matches!(read(&p, Format::Docx, 100), Err(Error::Broken(_))));
        std::fs::write(&p, "plain text").unwrap();
        assert!(read(&p, Format::Docx, 100).is_err());
    }
}
