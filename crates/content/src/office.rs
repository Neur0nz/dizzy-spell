//! Word, PowerPoint and Excel files (Office Open XML) and OpenDocument files: zips of XML.
//!
//! Each part is parsed as it inflates, so memory stays small whatever the part's size; a part
//! stops at [`Limits::max_inflate`] bytes and the file at four times that, and either marks the
//! text cut short (a part exactly the cap's size is whole). Only text the reader sees is kept:
//! Word's field codes and deleted text, Excel's shared-string indexes, and OpenDocument's
//! tracked changes (deleted text, and who changed what when) and comments' authors and dates
//! are left out; comments' text is kept. Measured in a prototype (2026-12-07, one thread): a
//! .docx in 0.07 ms, a .pptx in 0.23 ms, a .xlsx in 0.42 ms.
//!
//! The preview pane reads the same formats (crates/preview, `doc`) for their shape: headings,
//! runs and a first screen. Search wants every word as fast as it inflates, so this reader is
//! a flat stream instead.

use std::io::{BufReader, Read, Seek, SeekFrom};

use filetext::office::{entity, slides};
use memchr::memmem;
use quick_xml::events::Event;
use quick_xml::Reader;
use zip::result::ZipError;
use zip::ZipArchive;

use crate::{Kind, Limits, Refusal, Sink};

/// How much of a file that is no zip is looked at in one place.
const BLOCK: u64 = 256 << 10;

pub fn text(
    kind: Kind,
    mut file: impl Read + Seek,
    limits: &Limits,
    out: &mut Sink,
) -> Result<(), Refusal> {
    let mut z = match ZipArchive::new(&mut file) {
        Ok(z) => z,
        Err(e) => return Err(older(file)?.unwrap_or_else(|| refusal(e))),
    };
    let names: Vec<String> = z
        .file_names()
        .filter_map(|n| n.ok())
        .map(String::from)
        .collect();
    let parts = match kind {
        Kind::Word => word_parts(&names),
        Kind::Slides => {
            let links = whole(&mut z, "ppt/_rels/presentation.xml.rels", limits)?;
            let deck = whole(&mut z, "ppt/presentation.xml", limits)?;
            slide_parts(
                &names,
                &deck.unwrap_or_default(),
                &links.unwrap_or_default(),
            )
        }
        Kind::Sheet => sheet_parts(&names),
        Kind::OpenDocument => {
            if let Some(manifest) = whole(&mut z, "META-INF/manifest.xml", limits)? {
                if memmem::find(&manifest, b"encryption-data").is_some() {
                    return Err(Refusal::Encrypted);
                }
            }
            vec!["content.xml".to_string()]
        }
        _ => unreachable!("not an Office kind"),
    };
    if parts.is_empty() {
        return Err(Refusal::Broken("no document inside the zip".into()));
    }
    let style = if kind == Kind::OpenDocument {
        Style::Odf
    } else {
        Style::Ooxml
    };
    let mut budget = limits.max_inflate.saturating_mul(4);
    for name in parts {
        if out.full() || budget == 0 {
            out.mark_cut();
            break;
        }
        let f = match z.by_name(&name) {
            Ok(f) => f,
            Err(ZipError::FileNotFound) => continue,
            Err(e) => return Err(refusal(e)),
        };
        let cap = budget.min(limits.max_inflate);
        let mut counted = Counted {
            inner: f.take(cap),
            n: 0,
        };
        part(BufReader::new(&mut counted), style, out);
        // At the cap, the part was cut only if a byte follows: one exactly the cap's size is
        // whole. (A read error past the cap ends the part as one before it would.)
        if counted.n >= cap && matches!(counted.inner.get_mut().read(&mut [0]), Ok(1)) {
            out.mark_cut();
        }
        budget -= counted.n;
        out.line();
    }
    Ok(())
}

/// What to say of a file that is no zip but an OLE compound file: a password-protected Office
/// file keeps its zip encrypted in a stream of this name; otherwise it is an older .doc, .ppt or
/// .xls under a new name. The names are near the start, or else where the header says that they
/// begin (MS-CFB 2.2: in this sector, of 2 to the power of `shift` bytes, after the header's own).
fn older(mut file: impl Read + Seek) -> std::io::Result<Option<Refusal>> {
    let name: Vec<u8> = "EncryptedPackage"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    file.rewind()?;
    let mut buf = Vec::new();
    file.by_ref().take(BLOCK).read_to_end(&mut buf)?;
    if !buf.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        return Ok(None);
    }
    let mut encrypted = memmem::find(&buf, &name).is_some();
    if let (false, Some(&[a, b, c, d])) = (encrypted, buf.get(48..52)) {
        let (sector, shift) = (u32::from_le_bytes([a, b, c, d]), buf[30].min(12));
        file.seek(SeekFrom::Start((u64::from(sector) + 1) << shift))?;
        buf.clear();
        file.take(BLOCK).read_to_end(&mut buf)?;
        encrypted = memmem::find(&buf, &name).is_some();
    }
    Ok(Some(match encrypted {
        true => Refusal::Encrypted,
        false => Refusal::Unsupported,
    }))
}

/// The body, then headers, footers, footnotes, endnotes and comments.
fn word_parts(names: &[String]) -> Vec<String> {
    let mut parts: Vec<String> = names
        .iter()
        .filter(|n| *n == "word/document.xml")
        .cloned()
        .collect();
    let mut rest: Vec<String> = names
        .iter()
        .filter(|n| {
            n.strip_prefix("word/").is_some_and(|f| {
                !f.contains('/')
                    && f.ends_with(".xml")
                    && ["header", "footer", "footnotes", "endnotes", "comments"]
                        .iter()
                        .any(|p| f.starts_with(p))
            })
        })
        .cloned()
        .collect();
    rest.sort_by_key(|a| numbered(a));
    parts.extend(rest);
    parts
}

/// The slides in the order they are shown, then their notes.
fn slide_parts(names: &[String], deck: &[u8], links: &[u8]) -> Vec<String> {
    let mut parts = slides(deck, links, names.iter());
    parts.extend(in_folder(names, "ppt/notesSlides/", "notesSlide"));
    parts
}

/// The shared strings, then each sheet's own values.
fn sheet_parts(names: &[String]) -> Vec<String> {
    let mut parts: Vec<String> = names
        .iter()
        .filter(|n| *n == "xl/sharedStrings.xml")
        .cloned()
        .collect();
    parts.extend(in_folder(names, "xl/worksheets/", "sheet"));
    parts
}

/// `<folder><stem>N.xml` parts in number order.
fn in_folder(names: &[String], folder: &str, stem: &str) -> Vec<String> {
    let mut v: Vec<String> = names
        .iter()
        .filter(|n| {
            n.strip_prefix(folder)
                .and_then(|f| f.strip_prefix(stem))
                .is_some_and(|f| {
                    f.strip_suffix(".xml")
                        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                })
        })
        .cloned()
        .collect();
    v.sort_by_key(|a| numbered(a));
    v
}

/// A sort key that puts `x2` before `x10`.
fn numbered(name: &str) -> (String, usize, String) {
    let stem = name.trim_end_matches(".xml");
    let digits = stem.len() - stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (head, num) = stem.split_at(stem.len() - digits);
    (head.to_string(), num.len(), num.to_string())
}

/// A small part, whole (the OpenDocument manifest, a slide deck's list of slides).
fn whole(
    z: &mut ZipArchive<impl Read + Seek>,
    name: &str,
    limits: &Limits,
) -> Result<Option<Vec<u8>>, Refusal> {
    let f = match z.by_name(name) {
        Ok(f) => f,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(refusal(e)),
    };
    let mut v = Vec::new();
    let read = f.take(limits.max_inflate).read_to_end(&mut v);
    read.map_err(|e| refusal(e.into()))?;
    Ok(Some(v))
}

/// The zip reader's errors, its I/O errors too, are all damage: it gives some of its own as
/// those, and [`crate::file::Window`] knows when reading the file failed.
fn refusal(e: ZipError) -> Refusal {
    match e {
        ZipError::UnsupportedArchive(m) if m.contains("assword") => Refusal::Encrypted,
        e => Refusal::Broken(e.to_string()),
    }
}

/// Counts the bytes read through it.
struct Counted<R> {
    inner: R,
    n: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let k = self.inner.read(buf)?;
        self.n += k as u64;
        Ok(k)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    /// Office Open XML: text lives in `t` elements (`w:t`, `a:t`, a sheet's `t`), cell values
    /// in `v`.
    Ooxml,
    /// OpenDocument: every text node is text.
    Odf,
}

/// One part's text, as it inflates. An error ends the part with what it had: a damaged part
/// still gives the text before the damage. (One of reading the file does not go unnoticed, see
/// [`refusal`].)
fn part<R: std::io::BufRead>(src: R, style: Style, out: &mut Sink) {
    let mut r = Reader::from_reader(src);
    let mut buf = Vec::new();
    // Inside a `t` element (Office Open XML) or a cell's `v` that holds its own value.
    let mut keep = style == Style::Odf;
    // The type of the sheet cell being read: "s" means its `v` is an index, not text.
    let mut shared = false;
    // How deep the reader is, the depth of the OpenDocument annotation open there, and that
    // of an element left out with all it holds.
    let mut depth = 0usize;
    let mut annotation = None;
    let mut skip = None;
    loop {
        if out.full() {
            break;
        }
        let ev = match r.read_event_into(&mut buf) {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        if let Some(at) = skip {
            match ev {
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    if depth == at {
                        skip = None;
                    }
                    depth -= 1;
                }
                _ => {}
            }
            buf.clear();
            continue;
        }
        let end = matches!(ev, Event::End(_));
        if let Event::Start(_) = ev {
            depth += 1;
        }
        match ev {
            Event::Text(t) if keep => out.push_str(&t.xml10_content()),
            Event::CData(t) if keep => out.push_str(&t.into_inner()),
            Event::GeneralRef(g) if keep => {
                if let Some(c) = entity(&g) {
                    out.push_str(&c)
                }
            }
            Event::Start(e) => match (style, e.local_name().as_ref()) {
                (Style::Ooxml, "t") => keep = true,
                (Style::Ooxml, "v") => keep = !shared,
                (Style::Ooxml, "c") => {
                    shared = e
                        .attributes()
                        .flatten()
                        .any(|a| a.key.local_name().as_ref() == "t" && &*a.value == "s");
                }
                // Word's deleted text and field codes are not what the reader sees.
                (Style::Ooxml, "delText" | "instrText") => keep = false,
                // The content of the `mc:Choice` before it (a text box, say) once more, for
                // readers older than what that uses.
                (Style::Ooxml, "Fallback") => skip = Some(depth),
                // How a Japanese cell's text is pronounced, which the sheet does not show.
                (Style::Ooxml, "rPh") => skip = Some(depth),
                // Nor are OpenDocument's tracked changes, which hold the deleted text and who
                // changed what when, nor a comment's author and date (its text is kept).
                (Style::Odf, "tracked-changes") => skip = Some(depth),
                (Style::Odf, "creator" | "date" | "date-string")
                    if annotation == Some(depth - 1) =>
                {
                    skip = Some(depth)
                }
                (Style::Odf, "annotation") => {
                    annotation = Some(depth);
                    out.line();
                }
                _ => {}
            },
            Event::Empty(e) => match (style, e.local_name().as_ref()) {
                (_, "tab") | (Style::Odf, "s") => out.gap(),
                (_, "br" | "cr" | "line-break") => out.line(),
                // Word's hyphen that keeps a line together, an element of its own.
                (Style::Ooxml, "noBreakHyphen") => out.push_str("-"),
                _ => {}
            },
            Event::End(e) => match (style, e.local_name().as_ref()) {
                _ if annotation == Some(depth) => {
                    annotation = None;
                    out.line();
                }
                (Style::Ooxml, "t" | "v") => keep = false,
                (_, "p" | "h" | "si" | "row" | "tr" | "table-row") => out.line(),
                (_, "c" | "table-cell" | "tc") => out.gap(),
                _ => {}
            },
            _ => {}
        }
        if end {
            depth = depth.saturating_sub(1);
        }
        buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn zip(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in parts {
            z.start_file(*name, opts).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    fn read(kind: Kind, bytes: &[u8], limits: &Limits) -> Result<crate::Text, Refusal> {
        crate::extract_bytes(kind, bytes.to_vec(), limits)
    }

    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    #[test]
    fn a_text_box_is_read_once() {
        let text = "<w:txbxContent><w:p><w:r><w:t>Boxed</w:t></w:r></w:p></w:txbxContent>";
        let doc = format!(
            "<w:document {W}><w:body><w:p><w:r><mc:AlternateContent><mc:Choice Requires=\"wps\">\
             <w:drawing>{text}</w:drawing></mc:Choice><mc:Fallback><w:pict>{text}</w:pict>\
             </mc:Fallback></mc:AlternateContent></w:r></w:p><w:p><w:r><w:t>After</w:t></w:r>\
             </w:p></w:body></w:document>"
        );
        let t = read(
            Kind::Word,
            &zip(&[("word/document.xml", &doc)]),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(
            t.text.split_whitespace().collect::<Vec<_>>(),
            ["Boxed", "After"]
        );
    }

    #[test]
    fn word_body_headers_and_notes_without_fields_or_deletions() {
        let doc = format!(
            "<w:document {W}><w:body><w:p><w:r><w:t>Quarterly </w:t></w:r><w:r><w:t>plan</w:t>\
             </w:r></w:p><w:p><w:r><w:instrText>HYPERLINK x</w:instrText><w:t>Fish &amp; \
             chips</w:t><w:tab/><w:t>next</w:t><w:delText>gone</w:delText></w:r></w:p>\
             <w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc></w:tr></w:tbl>\
             </w:body></w:document>"
        );
        let header = format!("<w:hdr {W}><w:p><w:r><w:t>Confidential</w:t></w:r></w:p></w:hdr>");
        let bytes = zip(&[
            ("word/header1.xml", &header),
            ("word/document.xml", &doc),
            ("word/styles.xml", "<w:styles/>"),
        ]);
        let t = read(Kind::Word, &bytes, &Limits::default()).unwrap();
        assert_eq!(
            t.text,
            "Quarterly plan\nFish & chips next\na\nConfidential\n"
        );
        assert!(!t.cut);
    }

    #[test]
    fn a_hyphen_that_does_not_break_is_one() {
        let doc = format!(
            "<w:document {W}><w:body><w:p><w:r><w:t>well</w:t><w:noBreakHyphen/><w:t>known</w:t>\
             </w:r></w:p></w:body></w:document>"
        );
        let bytes = zip(&[("word/document.xml", &doc)]);
        let t = read(Kind::Word, &bytes, &Limits::default()).unwrap();
        assert_eq!(t.text, "well-known\n");
    }

    #[test]
    fn a_cells_pronunciation_is_not_its_text() {
        let shared = "<sst><si><t>東京</t><rPh sb=\"0\" eb=\"2\"><t>トウキョウ</t></rPh>\
                      <phoneticPr fontId=\"1\"/></si></sst>";
        let bytes = zip(&[("xl/sharedStrings.xml", shared)]);
        let t = read(Kind::Sheet, &bytes, &Limits::default()).unwrap();
        assert_eq!(t.text, "東京\n");
    }

    #[test]
    fn slides_in_number_order_then_notes() {
        let slide = |s: &str| format!("<p:sld><a:p><a:r><a:t>{s}</a:t></a:r></a:p></p:sld>");
        let bytes = zip(&[
            ("ppt/slides/slide10.xml", &slide("ten")),
            ("ppt/slides/slide2.xml", &slide("two")),
            ("ppt/slides/_rels/slide2.xml.rels", "<x/>"),
            ("ppt/notesSlides/notesSlide1.xml", &slide("note")),
            ("ppt/slideLayouts/slideLayout1.xml", &slide("layout")),
        ]);
        let t = read(Kind::Slides, &bytes, &Limits::default()).unwrap();
        assert_eq!(t.text, "two\nten\nnote\n");
    }

    #[test]
    fn sheet_shared_and_inline_strings_and_numbers_but_not_indexes() {
        let shared = "<sst><si><t>Name</t></si><si><r><t>Bud</t></r><r><t>get</t></r></si></sst>";
        let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c>
            <c r="B1" t="inlineStr"><is><t>Total</t></is></c></row><row r="2">
            <c r="A2"><v>2024</v></c><c r="B2" t="str"><f>A2*2</f><v>4048</v></c></row>
            </sheetData></worksheet>"#;
        let bytes = zip(&[
            ("xl/sharedStrings.xml", shared),
            ("xl/worksheets/sheet1.xml", sheet),
        ]);
        let t = read(Kind::Sheet, &bytes, &Limits::default()).unwrap();
        assert_eq!(t.text, "Name\nBudget\nTotal\n2024 4048\n");
    }

    #[test]
    fn opendocument_text_with_spaces_and_cells() {
        let content = "<office:document-content><office:body><office:text><text:h>Title</text:h>\
                       <text:p>one<text:s/>two<text:tab/>three<text:line-break/>four</text:p>\
                       <table:table><table:table-row><table:table-cell><text:p>x</text:p>\
                       </table:table-cell><table:table-cell><text:p>y</text:p></table:table-cell>\
                       </table:table-row></table:table></office:text></office:body>\
                       </office:document-content>";
        let bytes = zip(&[
            ("content.xml", content),
            ("META-INF/manifest.xml", "<manifest/>"),
        ]);
        let t = read(Kind::OpenDocument, &bytes, &Limits::default()).unwrap();
        assert_eq!(t.text, "Title\none two three\nfour\nx\ny\n");
    }

    #[test]
    fn opendocument_comments_without_their_author_and_date_nor_deleted_text() {
        let content = "<office:document-content><office:body><office:text>\
                       <text:tracked-changes><text:changed-region text:id=\"c1\"><text:deletion>\
                       <office:change-info><dc:creator>Ann</dc:creator>\
                       <dc:date>2026-01-02T03:04:05</dc:date></office:change-info>\
                       <text:p>removed words</text:p></text:deletion></text:changed-region>\
                       </text:tracked-changes>\
                       <text:p>Budget<office:annotation><dc:creator>Bob</dc:creator>\
                       <dc:date>2026-02-03T00:00:00</dc:date>\
                       <meta:date-string>02/03/2026</meta:date-string>\
                       <text:p>check this</text:p></office:annotation> due \
                       <text:date>March 3</text:date><text:change text:change-id=\"c1\"/></text:p>\
                       </office:text></office:body></office:document-content>";
        let bytes = zip(&[("content.xml", content)]);
        let t = read(Kind::OpenDocument, &bytes, &Limits::default()).unwrap();
        assert_eq!(t.text, "Budget\ncheck this\n due March 3\n");
    }

    #[test]
    fn a_part_exactly_at_the_inflate_cap_is_whole() {
        let doc = format!("<w:document {W}><w:body><w:p><w:r><w:t>all here</w:t></w:r></w:p></w:body></w:document>");
        let bytes = zip(&[("word/document.xml", &doc)]);
        let at = |cap: usize| {
            let limits = Limits {
                max_inflate: cap as u64,
                ..Limits::default()
            };
            read(Kind::Word, &bytes, &limits).unwrap()
        };
        let t = at(doc.len());
        assert_eq!((t.text.as_str(), t.cut), ("all here\n", false));
        assert!(at(doc.len() - 1).cut);
    }

    #[test]
    fn encrypted_opendocument_and_ooxml_are_refused_as_such() {
        let bytes = zip(&[
            ("content.xml", "\u{1}\u{2}"),
            (
                "META-INF/manifest.xml",
                "<m><manifest:encryption-data/></m>",
            ),
        ]);
        assert_eq!(
            read(Kind::OpenDocument, &bytes, &Limits::default()),
            Err(Refusal::Encrypted)
        );
        let mut ole = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        ole.extend("EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(
            read(Kind::Word, &ole, &Limits::default()),
            Err(Refusal::Encrypted)
        );
        ole.truncate(8);
        assert_eq!(
            read(Kind::Word, &ole, &Limits::default()),
            Err(Refusal::Unsupported)
        );
    }

    /// The text of a file of `len` bytes that `file` reads, `step` at a time.
    fn read_parts(
        kind: Kind,
        len: usize,
        step: usize,
        file: crate::file::ReadAt,
    ) -> Result<crate::Text, Refusal> {
        let window = crate::file::Window::new(file, len as u64, step, &|| ());
        crate::extract_office(kind, window, &Limits::default())
    }

    /// Reads `buf` from `at` on in `file`, which goes on with zeros.
    fn copy(file: &[u8], buf: &mut [u8], at: u64) -> std::io::Result<usize> {
        let from = file.get(at as usize..).unwrap_or_default();
        let n = from.len().min(buf.len());
        buf[..n].copy_from_slice(&from[..n]);
        buf[n..].fill(0);
        Ok(buf.len())
    }

    /// Text that does not deflate to nothing.
    fn words(n: usize) -> String {
        let mut rng = testkit::Rng(n as u64);
        (0..n).map(|_| format!("{} ", rng.next())).collect()
    }

    /// Whichever read fails, the file is not taken for a damaged or a shorter one.
    #[test]
    fn a_read_that_fails_is_told() {
        let t = |s: &str| format!("<x><t>{s}</t></x>");
        let word = zip(&[
            ("word/document.xml", &t(&words(300))),
            ("word/media/image1.png", &words(300)),
            ("word/header1.xml", &t("header")),
        ]);
        let slides = zip(&[
            ("ppt/slides/slide1.xml", &t(&words(300))),
            ("ppt/_rels/presentation.xml.rels", "<x/>"),
            ("ppt/media/image1.png", &words(300)),
            ("ppt/presentation.xml", "<x/>"),
        ]);
        let manifest = format!("<x>{}</x>", words(300));
        let open = zip(&[
            ("META-INF/manifest.xml", &manifest),
            ("content.xml", "<x>text</x>"),
        ]);
        let mut old = vec![0xD0, 0xCF, 0x11, 0xE0];
        old.resize(5000, 0);
        for (kind, bytes, fine) in [
            (Kind::Word, word, true),
            (Kind::Slides, slides, true),
            (Kind::OpenDocument, open, true),
            (Kind::Word, old, false),
        ] {
            let reads = std::cell::Cell::new(0);
            let read = |fails: usize| {
                reads.set(0);
                read_parts(kind, bytes.len(), 1000, &|buf, at| {
                    reads.set(reads.get() + 1);
                    match reads.get() == fails {
                        // As a damaged part ends, for the readers above.
                        true => Err(std::io::ErrorKind::UnexpectedEof.into()),
                        false => copy(&bytes, buf, at),
                    }
                })
            };
            assert_eq!(read(0).is_ok(), fine);
            let all = reads.get();
            assert!(all > 4, "{kind:?}: {all}");
            for fails in 1..=all {
                let got = read(fails);
                assert!(matches!(got, Err(Refusal::Io(_))), "{fails}: {got:?}");
                assert_eq!(reads.get(), fails, "and not asked again");
            }
        }
    }

    /// Damage is no failure to read, so that it is not tried again and again.
    #[test]
    fn a_damaged_file_is_broken_or_gives_the_text_before_the_damage() {
        let doc = words(2000).replace(' ', "</t><t> ");
        let doc = format!("<x><t>{doc}</t></x>");
        let mut bytes = zip(&[("word/document.xml", &doc)]);
        let whole = read(Kind::Word, &bytes, &Limits::default()).unwrap().text;
        let middle = bytes.len() / 2;
        bytes[middle..middle + 100].fill(0xFF);
        let t = read(Kind::Word, &bytes, &Limits::default()).unwrap().text;
        assert!(t.len() < whole.len());
        let before = whole.len() / 4;
        assert!(t[..before] == whole[..before]);
        let mut bytes = zip(&[("META-INF/manifest.xml", &doc), ("content.xml", "<x/>")]);
        bytes[middle..middle + 100].fill(0xFF);
        let t = read(Kind::OpenDocument, &bytes, &Limits::default());
        assert!(matches!(t, Err(Refusal::Broken(_))), "{t:?}");
    }

    /// Parts that lie far apart, read in turns, cost a read each.
    #[test]
    fn a_file_whose_parts_lie_scattered_is_read_only_so_far() {
        let (most, step) = (crate::file::MOST as usize, crate::file::STEP);
        let turns = most / step;
        for (headers, fine) in [(turns / 2, true), (turns * 2, false)] {
            // The odd ones first, then a picture, then the even ones.
            let name = |i: usize| format!("word/header{i}.xml");
            let mut names: Vec<String> = (0..headers).skip(1).step_by(2).map(name).collect();
            names.push("word/media/image1.bmp".into());
            names.extend((0..headers).step_by(2).map(name));
            let picture = words(step / 8);
            let parts = names.iter().map(|n| match n.ends_with("bmp") {
                true => (&**n, &*picture),
                false => (&**n, "<x><t>a</t></x>"),
            });
            let bytes = zip(&parts.collect::<Vec<_>>());
            let read = std::cell::Cell::new(0);
            let got = read_parts(Kind::Word, bytes.len(), step, &|buf, at| {
                read.set(read.get() + buf.len());
                copy(&bytes, buf, at)
            });
            assert!(read.get() > headers.min(turns) * step * 9 / 10);
            assert!(read.get() <= most, "{} of {}", read.get(), bytes.len());
            match got {
                Ok(t) => assert!(fine && t.text == "a\n".repeat(headers)),
                Err(e) => assert!(!fine && matches!(e, Refusal::TooBig(_)), "{e}"),
            }
        }
    }

    /// A big file that is no zip may be another kind of document, or nothing much.
    #[test]
    fn of_a_file_that_is_no_zip_little_is_read() {
        let mut start = vec![0; 512];
        start[..4].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0]);
        // Sectors of 4 KiB, the names in the one 40 GiB in.
        let sector: u64 = 10 << 20;
        start[30] = 12;
        start[48..52].copy_from_slice(&(sector as u32 - 1).to_le_bytes());
        let name = "EncryptedPackage".encode_utf16();
        let name: Vec<u8> = name.flat_map(u16::to_le_bytes).collect();
        for (named, want) in [(true, Refusal::Encrypted), (false, Refusal::Unsupported)] {
            let read = std::cell::Cell::new(0);
            let file = |buf: &mut [u8], at: u64| {
                read.set(read.get() + buf.len());
                let n = copy(&start, buf, at)?;
                let names = (sector << 12) + 512;
                if let Some(i) = names.checked_sub(at).filter(|i| *i < 1000 && named) {
                    buf[i as usize..][..name.len()].copy_from_slice(&name);
                }
                Ok(n)
            };
            let got = read_parts(Kind::Word, 60 << 30, crate::file::STEP, &file);
            assert_eq!(got, Err(want));
            assert!(read.get() < 2 << 20, "{}", read.get());
        }
    }

    #[test]
    fn not_a_zip_or_no_document_is_broken() {
        assert!(matches!(
            read(Kind::Word, b"hello", &Limits::default()),
            Err(Refusal::Broken(_))
        ));
        let bytes = zip(&[("other.xml", "<x/>")]);
        assert!(matches!(
            read(Kind::Word, &bytes, &Limits::default()),
            Err(Refusal::Broken(_))
        ));
    }

    #[test]
    fn a_zip_bomb_stops_at_the_inflate_cap() {
        let big = format!(
            "<w:document {W}><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:body></w:document>",
            "a".repeat(1 << 20)
        );
        let bytes = zip(&[("word/document.xml", &big)]);
        assert!(bytes.len() < 8 << 10, "deflate squeezes the repeat");
        let limits = Limits {
            max_inflate: 64 << 10,
            ..Limits::default()
        };
        let t = read(Kind::Word, &bytes, &limits).unwrap();
        assert!(t.cut);
        assert!(t.text.len() < 64 << 10);
    }

    #[test]
    fn text_stops_at_its_own_cap() {
        let doc = format!(
            "<w:document {W}><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:body></w:document>",
            "word ".repeat(1000)
        );
        let bytes = zip(&[("word/document.xml", &doc)]);
        let limits = Limits {
            max_text: 100,
            ..Limits::default()
        };
        let t = read(Kind::Word, &bytes, &limits).unwrap();
        assert!(t.cut);
        assert_eq!(t.text.len(), 100);
    }
}
