//! What a preview shows, by its kind.

use std::hash::Hash;

use super::*;
use iced::widget::column;

fn hashed(what: &impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    what.hash(&mut h);
    std::hash::Hasher::finish(&h)
}

/// The file's content in a sunken box that scrolls; reaching its end reads further.
pub(crate) fn preview_box<'a>(
    t: Tokens,
    p: &'a Preview,
    items: &'a [markdown::Item],
    inner: f32,
) -> El<'a> {
    let more = p.more;
    // A grid fills the box to its edges; text sits in from them, as in `lines`.
    let mut pad = Padding::from([crate::lines::PAD_Y, crate::lines::PAD_X]);
    let width = inner - 2.0 * crate::lines::PAD_X;
    // What a long preview's rows are remembered for (`tall`): the file as it is now, however far
    // it was read, and the person's text size.
    let what = hashed(&(p.ask.file(), tk::sizes().caption.to_bits()));
    let body: El = match &p.body {
        Body::None | Body::Note(_) => Space::new().into(),
        Body::Sheet(sheet) => {
            pad = Padding::ZERO;
            crate::sheetgrid::grid(&sheet.drawn, t).into()
        }
        // Draws only the lines in view, and scrolls on its own.
        Body::Lines(_) => Space::new().into(),
        Body::Markdown(_) => prose(t, items, width, what),
        Body::Picture(pic) => picture(t, pic, width, f32::INFINITY),
        Body::Pages { pages, total } => pdf_pages(t, pages, *total, width),
        Body::Doc(blocks) => doc_blocks(t, blocks, width, what),
        Body::Listing { entries, total } => archive_listing(t, entries, *total, width, what),
    };
    // Another file starts at its top.
    let file = hashed(&p.ask.path);
    if let Body::Lines(lines) = &p.body {
        let view = crate::lines::view(lines, file, t, Message::PreviewLines);
        return sunken(t, crate::touch::pan(view)).into();
    }
    // A photo shows whole, one taller than wide too. What is far taller than the box, a
    // screenshot of a long page, would be a strip that way: it keeps its width and scrolls.
    if let Body::Picture(pic) = &p.body {
        if pic.height <= LONG * pic.width {
            let whole = iced::widget::responsive(move |room| {
                let tall = (room.height - 2.0 * crate::lines::PAD_Y).max(PICTURE_LEAST);
                let shown = container(picture(t, pic, width, tall)).padding(pad);
                crate::touch::pan(thin_scrollable(t, shown))
            });
            return sunken(t, whole).into();
        }
    }
    let scroll = thin_scrollable(t, container(body).padding(pad))
        .direction(iced::widget::scrollable::Direction::Both {
            vertical: thin_bar(styles::THUMB).spacing(0),
            horizontal: thin_bar(styles::THUMB).spacing(0),
        })
        .width(Length::Fill)
        .height(Length::Fill)
        // The middle button scrolls toward the pointer, as in a browser.
        .auto_scroll(true)
        .on_scroll(move |v| {
            // Near the end: read further, once (the window ignores repeats while it reads).
            let left = v.content_bounds().height - v.bounds().height - v.absolute_offset().y;
            if more && left < 400.0 {
                Message::PreviewMore
            } else {
                Message::Noop
            }
        });
    // A step not near the end says nothing: the scrollable redraws itself as it moves.
    let scroll = crate::quiet::quiet(scroll, |m| !matches!(m, Message::Noop));
    let scroll = crate::steady::steady(inner, scroll);
    let scroll = crate::touch::pan(crate::lines::release_ends(scroll, file));
    let framed = sunken(t, scroll);
    match &p.body {
        Body::Sheet(sheet) => column![framed, sheet_tabs(t, sheet)]
            .spacing(tk::SPACE_SM)
            .height(Length::Fill)
            .into(),
        _ => framed.into(),
    }
}

/// How many times as high as it is wide a picture may be and still show whole.
const LONG: u32 = 3;

/// The least height a picture that shows whole is given: in a lower pane, a phone's on its side,
/// it scrolls rather than shrink to a stamp.
const PICTURE_LEAST: f32 = 120.0;

/// A picture and, under it, its size, in at most `width` by `tall`. Never larger than its pixels,
/// so that small ones stay sharp.
fn picture(t: Tokens, pic: &crate::preview::Picture, width: f32, tall: f32) -> El<'_> {
    let note = match (pic.full, pic.system) {
        (Some((w, h)), _) => Some(format!(
            "{} \u{d7} {} px",
            group(u64::from(w)),
            group(u64::from(h))
        )),
        (None, true) => Some("Thumbnail from the system".to_string()),
        (None, false) => None,
    };
    let note = note.map(|n| label(n, tk::sizes().caption, t.ink_muted));
    let under = note
        .as_ref()
        .map_or(0.0, |_| tk::SPACE_MD + tk::line(tk::sizes().caption));
    let (own_w, own_h) = (pic.width.max(1) as f32, pic.height.max(1) as f32);
    let shrunk = (width / own_w).min((tall - under) / own_h).min(1.0);
    let image = iced::widget::image(pic.handle.clone())
        .width((own_w * shrunk).max(1.0))
        .height((own_h * shrunk).max(1.0))
        .content_fit(iced::ContentFit::Contain);
    let shown = column![image]
        .extend(note.map(El::from))
        .spacing(tk::SPACE_MD)
        .align_x(Alignment::Center);
    container(shown)
        .width(width)
        .align_x(Alignment::Center)
        .into()
}

/// Under a sheet: the workbook's tabs (click one to show it) and how much of the sheet shows.
fn sheet_tabs<'a>(t: Tokens, sheet: &'a crate::sheets::Sheet) -> El<'a> {
    let mut tabs = row![].spacing(tk::SPACE_XXS).align_y(Alignment::Center);
    let pad = if crate::system::touch() {
        tk::SPACE_LG
    } else {
        tk::SPACE_XXS
    };
    if sheet.tabs.len() > 1 {
        for (i, name) in sheet.tabs.iter().enumerate() {
            let on = i == sheet.tab;
            let name = fit_text(&data::shown(name), 140.0, tk::sizes().caption);
            let tab = button(
                label(
                    name,
                    tk::sizes().caption,
                    if on { t.ink } else { t.ink_muted },
                )
                .font(if on { SANS_SEMIBOLD } else { sans() }),
            )
            .padding([pad, tk::SPACE_MD])
            .on_press_maybe((!on).then_some(Message::PreviewSheet(i)))
            .style(styles::tab(t, tk::RADIUS_SM, on));
            tabs = tabs.push(tab);
        }
    }
    let count = row_count(sheet);
    let tabs = scrollable(tabs)
        .direction(scrollable::Direction::Horizontal(
            thin_bar(TABS_BAR).spacing(0),
        ))
        .width(Length::Fill);
    let tabs = crate::touch::pan(tabs);
    row![tabs, label(count, tk::sizes().caption, t.ink_faint)]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center)
        .into()
}

/// "200 of 5,000 rows, 60 of 90 columns", as far as the file says how many it has.
fn row_count(sheet: &crate::sheets::Sheet) -> String {
    let shown = group(u64::from(sheet.rows));
    let mut count = match sheet.total_rows {
        None => format!("First {}", counted(u64::from(sheet.rows), "row")),
        Some(all) if all > sheet.rows => format!("{shown} of {} rows", group(u64::from(all))),
        Some(_) => counted(u64::from(sheet.rows), "row"),
    };
    if sheet.total_cols > sheet.cols {
        count.push_str(&format!(
            ", {} of {} columns",
            sheet.cols,
            group(u64::from(sheet.total_cols))
        ));
    }
    count
}

/// The sheet tabs' scrollbar: thinner than the others, under a single line of tabs.
const TABS_BAR: f32 = styles::THUMB / 2.0;

/// A PDF's pages one under another, each scaled to the box's width, with the page count under
/// the last one when more pages exist than are drawn.
fn pdf_pages<'a>(t: Tokens, pages: &'a [crate::preview::Page], total: usize, width: f32) -> El<'a> {
    let mut col = column![].spacing(tk::SPACE_MD).width(width);
    for p in pages {
        let h = width * p.height as f32 / p.width.max(1) as f32;
        col = col.push(
            container(
                iced::widget::image(p.image.clone())
                    .width(width)
                    .height(h)
                    .filter_method(iced::widget::image::FilterMethod::Linear),
            )
            .style(styles::page_frame(t)),
        );
    }
    let caption = if total == 1 {
        "1 page".to_string()
    } else if pages.len() == 1 {
        format!("Page 1 of {}", group(total as u64))
    } else if pages.len() < total {
        format!("Pages 1 to {} of {}", pages.len(), group(total as u64))
    } else {
        format!("{} pages", group(total as u64))
    };
    col.push(label(caption, tk::sizes().caption, t.ink_muted))
        .into()
}

/// A document's text: headings larger and semibold, list items bulleted and indented, table
/// rows with their cells split by a bar, and a rule where each slide starts.
fn doc_blocks<'a>(t: Tokens, blocks: &'a [crate::preview::Block], width: f32, what: u64) -> El<'a> {
    use crate::preview::BlockKind as K;
    let s = tk::sizes();
    // As much over the next heading as on the desktop.
    let first = tk::QUERY * s.heading / tk::HEADING;
    let block = move |i: usize| {
        let b = &blocks[i];
        let gap = if i == 0 { 0.0 } else { tk::SPACE_MD };
        let (size, semibold) = match b.kind {
            K::Heading(1) => (first, true),
            K::Heading(2) => (s.heading, true),
            K::Heading(_) => (s.body, true),
            _ => (s.body, false),
        };
        if let K::Slide(n) = b.kind {
            let slide = column![
                container(Space::new())
                    .width(Length::Fill)
                    .height(1)
                    .style(styles::solid(t.divider)),
                label(format!("Slide {n}"), s.caption, t.ink_muted),
            ];
            return under(gap, slide.spacing(tk::SPACE_SM));
        }
        let mut spans: Vec<Span<'a, Message>> = Vec::new();
        for r in &b.runs {
            let bold = semibold || r.bold;
            spans.push(
                span(r.text.as_str())
                    .font(if bold { SANS_SEMIBOLD } else { sans() })
                    .underline(r.underline)
                    .color(if r.italic && !bold {
                        t.ink_muted
                    } else {
                        t.ink
                    }),
            );
        }
        let para = rich_text(spans)
            .size(size)
            .line_height(1.4)
            .wrapping(Wrapping::WordOrGlyph);
        let el: El = match b.kind {
            K::ListItem(level) => row![
                label("•", s.body, t.ink_muted),
                container(para).width(Length::Fill)
            ]
            .spacing(tk::SPACE_SM)
            .padding(Padding {
                left: tk::SPACE_LG * level as f32,
                ..Padding::ZERO
            })
            .into(),
            _ => para.into(),
        };
        under(gap, el)
    };
    container(crate::tall::blocks(what, blocks.len(), block))
        .width(width)
        .into()
}

/// `block` with `gap` above it.
fn under<'a>(gap: f32, block: impl Into<El<'a>>) -> El<'a> {
    container(block)
        .padding(Padding {
            top: gap,
            ..Padding::ZERO
        })
        .into()
}

/// Between the lines of a listing.
const LISTED_GAP: f32 = tk::SPACE_XS;

/// Less room than this for the folder of a listed entry shows no more than a letter or two.
const FOLDER_LEAST: f32 = 32.0;

/// What an archive or a folder holds, a line an entry, with the count above. Only the lines
/// in view are made: there may be thousands.
fn archive_listing<'a>(
    t: Tokens,
    entries: &'a [crate::preview::Entry],
    total: Option<usize>,
    width: f32,
    what: u64,
) -> El<'a> {
    let head = match total {
        Some(1) => "1 item".to_string(),
        Some(n) => format!("{} items", group(n as u64)),
        None => format!("{}+ items", group(entries.len() as u64)),
    };
    let col = column![label(head, tk::sizes().caption, t.ink_muted)]
        .spacing(tk::SPACE_SM)
        .width(width);
    if entries.is_empty() {
        return col.into();
    }
    // A line is as tall as its text.
    let caption = iced::Pixels(tk::sizes().caption);
    let high = text::LineHeight::default().to_absolute(caption).0;
    let line = move |i: usize| entry_line(t, &entries[i], width);
    let lines = crate::tall::rows(what, entries.len(), LISTED_GAP, move |_| high, line);
    col.push(lines).into()
}

/// A listed entry, its name cut to a line's width: the name, then the folder it sits in,
/// fainter, in the room the name leaves.
struct Listed<'a> {
    folder: &'a str,
    name: String,
    /// After a folder's name.
    slash: &'static str,
    /// What the name leaves.
    left: f32,
}

impl Listed<'_> {
    fn of(e: &crate::preview::Entry, width: f32) -> Listed<'_> {
        let (folder, name) = e.path.rsplit_once('/').unwrap_or(("", &e.path));
        let slash = if e.dir { "/" } else { "" };
        let room = width - size_w() - tk::SPACE_MD - sans_width(slash, tk::sizes().caption);
        let name = fit_text(name, room, tk::sizes().caption);
        let left = room - sans_width(&name, tk::sizes().caption) - tk::SPACE_LG;
        Listed {
            folder,
            name,
            slash,
            left,
        }
    }

    /// The folder's room, where it shows.
    fn folder_room(&self) -> Option<f32> {
        (!self.folder.is_empty() && self.left > FOLDER_LEAST).then_some(self.left)
    }
}

/// The room for a listed entry's size.
fn size_w() -> f32 {
    (SIZE_W * tk::sizes().caption / tk::MEASURED_AT).ceil()
}

/// An entry's line: the path (a folder's with a trailing slash) and its size.
fn entry_line(t: Tokens, e: &crate::preview::Entry, width: f32) -> El<'_> {
    let l = Listed::of(e, width);
    let ink = if e.dir { t.ink_muted } else { t.ink };
    let named = format!("{}{}", data::name_shown(&l.name), l.slash);
    let inside = l
        .folder_room()
        .map(|room| folder_label(l.folder, room, t.ink_faint).into());
    row![
        container(
            row![label(named, tk::sizes().caption, ink)]
                .extend(inside)
                .spacing(tk::SPACE_LG)
        )
        .width(Length::Fill)
        .clip(true),
        container(label(e.size.as_str(), tk::sizes().caption, t.ink_muted))
            .width(size_w())
            .align_x(Alignment::End),
    ]
    .spacing(tk::SPACE_MD)
    .into()
}

/// A row of Markdown: an item, or one bullet of a list that is an item, as a file may be one long
/// list.
#[derive(Clone, Copy)]
enum Part<'a> {
    Item(usize, &'a markdown::Item),
    Bullet {
        item: usize,
        /// The number of the list's first, if it has numbers.
        start: Option<u64>,
        bullets: &'a [markdown::Bullet],
        at: usize,
    },
}

/// The rows of `items`.
fn parts(items: &[markdown::Item]) -> Vec<Part<'_>> {
    let mut parts = Vec::with_capacity(items.len());
    for (item, shown) in items.iter().enumerate() {
        let list = match shown {
            markdown::Item::List { start, bullets } => Some((*start, bullets.as_slice())),
            _ => None,
        };
        // Iced makes the numbers of a list as wide as its last needs: where the first would have
        // less room alone, the list stays whole.
        let digits = |n: u64| (n as f32).log10().ceil();
        let room = |n: u64| (digits(n) / 2.0).ceil();
        let list = list.filter(|(start, bullets)| {
            start.is_none_or(|n| room((n + 1).max(1)) == room(n + bullets.len() as u64))
        });
        match list {
            Some((start, bullets)) => parts.extend((0..bullets.len()).map(|at| Part::Bullet {
                item,
                start,
                bullets,
                at,
            })),
            None => parts.push(Part::Item(item, shown)),
        }
    }
    parts
}

/// How large the texts of Markdown are.
fn prose_sizes(t: Tokens) -> markdown::Settings {
    let (body, style) = (tk::sizes().body, styles::markdown_text(t));
    let mut settings = markdown::Settings::with_text_size(body, style);
    settings.code_size = tk::sizes().caption.into();
    // Iced's headings are up to twice the text, which on a phone is a word a line.
    if crate::system::touch() {
        settings.h1_size = (body * 1.5).into();
        settings.h2_size = (body * 1.3).into();
        settings.h3_size = (body * 1.15).into();
        for size in [
            &mut settings.h4_size,
            &mut settings.h5_size,
            &mut settings.h6_size,
        ] {
            *size = body.into();
        }
    }
    settings
}

/// Markdown, as `markdown::view_with` shows it, but for what is out of view, which is not made.
fn prose<'a>(t: Tokens, items: &'a [markdown::Item], width: f32, what: u64) -> El<'a> {
    let settings = prose_sizes(t);
    let parts = parts(items);
    let n = parts.len();
    // Read further, a list may get numbers that want more room, and be one row from then on: the
    // rows after it are others.
    let whole = |part: &Part| matches!(part, Part::Item(_, markdown::Item::List { .. }));
    let whole: Vec<usize> = (0..n).filter(|&i| whole(&parts[i])).collect();
    let what = hashed(&(what, whole));
    let part = move |i: usize| {
        let spacing = settings.spacing.0;
        let below = |item: usize| if item == 0 { 0.0 } else { spacing };
        match parts[i] {
            Part::Item(i, item) => under(below(i), markdown::item(&Prose(t), settings, item, i)),
            Part::Bullet {
                item,
                start,
                bullets,
                at,
            } => {
                let gap = if at == 0 { below(item) } else { spacing * 0.75 };
                let bullet = &bullets[at..=at];
                let bullet = match start {
                    None => markdown::unordered_list(&Prose(t), settings, bullet),
                    Some(n) => markdown::ordered_list(&Prose(t), settings, n + at as u64, bullet),
                };
                under(gap, bullet)
            }
        }
    };
    container(crate::tall::blocks(what, n, part))
        .width(width)
        .into()
}

/// How the preview shows Markdown: as Iced's default does, but headings in semibold, so
/// they read as headings and not only as larger text, code on a sunken block in the mono
/// face, and a picture as its description (none is fetched).
struct Prose(Tokens);

/// `spans` with the body face changed to `font`; bold, italic and code keep theirs.
fn in_font(
    text: &markdown::Text,
    settings: markdown::Settings,
    font: iced::Font,
) -> Vec<Span<'static, markdown::Uri>> {
    let spans = text.spans(settings.style);
    let own = |s: &Span<'static, _>| s.font.is_some_and(|f| f != settings.style.font);
    let set = |s: &Span<'static, _>| {
        if own(s) {
            s.clone()
        } else {
            s.clone().font(font)
        }
    };
    spans.iter().map(set).collect()
}

impl<'a> markdown::Viewer<'a, Message> for Prose {
    fn on_link_click(url: markdown::Uri) -> Message {
        Message::OpenLink(url.to_string())
    }

    fn code_block(
        &self,
        settings: markdown::Settings,
        _: Option<&'a str>,
        _: &'a str,
        lines: &'a [markdown::Text],
    ) -> El<'a> {
        let t = self.0;
        let lines = lines.iter().map(|line| {
            iced::widget::rich_text(in_font(line, settings, crate::MONO))
                .on_link_click(Self::on_link_click)
                .size(settings.code_size)
                .into()
        });
        let code = container(iced::widget::column(lines)).padding(tk::SPACE_MD);
        let code = scrollable(code)
            .direction(scrollable::Direction::Horizontal(thin_bar(styles::THUMB)))
            .style(styles::scroll(t));
        container(code)
            .width(Length::Fill)
            .style(styles::code_block(t))
            .into()
    }

    fn image(
        &self,
        settings: markdown::Settings,
        _: &'a markdown::Uri,
        _: &'a str,
        alt: &markdown::Text,
    ) -> El<'a> {
        let spans = in_font(alt, settings, sans()).into_iter();
        iced::widget::rich_text(spans.map(|s| s.color(self.0.ink_muted)).collect::<Vec<_>>())
            .on_link_click(Self::on_link_click)
            .size(settings.text_size)
            .into()
    }

    fn heading(
        &self,
        settings: markdown::Settings,
        level: &'a markdown::HeadingLevel,
        text: &'a markdown::Text,
        index: usize,
    ) -> El<'a> {
        let spans = in_font(text, settings, SANS_SEMIBOLD);
        let size = match level {
            markdown::HeadingLevel::H1 => settings.h1_size,
            markdown::HeadingLevel::H2 => settings.h2_size,
            markdown::HeadingLevel::H3 => settings.h3_size,
            markdown::HeadingLevel::H4 => settings.h4_size,
            markdown::HeadingLevel::H5 => settings.h5_size,
            markdown::HeadingLevel::H6 => settings.h6_size,
        };
        let top = if index > 0 {
            settings.text_size.0 / 2.0
        } else {
            0.0
        };
        container(
            iced::widget::rich_text(spans)
                .on_link_click(Self::on_link_click)
                .size(size),
        )
        .padding(Padding {
            top,
            ..Padding::ZERO
        })
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use iced::advanced::widget::Tree;
    use iced::widget::column;
    use iced::Size;

    #[test]
    fn a_sheet_counts_its_rows_only_as_far_as_it_knows() {
        let Body::Sheet(s) = sheet_body("x") else {
            unreachable!()
        };
        let mut s = (*s).clone();
        assert_eq!(row_count(&s), "1 of 5,000 rows, 1 of 90 columns");
        (s.rows, s.total_rows, s.total_cols) = (200, None, 1);
        assert_eq!(row_count(&s), "First 200 rows");
        s.total_rows = Some(200);
        assert_eq!(row_count(&s), "200 rows");
    }

    /// A long name in a listing is cut in its middle and keeps its extension, at the right
    /// for a Hebrew one too.
    #[test]
    fn listed_names_are_cut_to_fit_and_keep_their_extension() {
        let long = "\u{5de}\u{5e1}\u{5de}\u{5da} ".repeat(20) + "2026.txt";
        let entry = |path: &str| crate::preview::Entry {
            path: path.into(),
            dir: false,
            size: "12 KB".into(),
            modified: String::new(),
        };
        let entries = [entry(&long), entry("docs/plan.md")];
        let el = archive_listing(app_tokens(), &entries, Some(2), 300.0, 0);
        let all = placed_in(el, Size::new(300.0, 400.0));
        let name = all.iter().find(|(s, _)| s.contains('\u{2026}')).unwrap();
        assert!(name.0.ends_with(".txt"), "{}", name.0);
        assert!(name.1.width <= 300.0 - SIZE_W, "{:?}", name.1);
        assert!(all.iter().any(|(s, _)| s.contains("docs")));
    }

    /// Every line of a listing is where a column of all of them would put it, with a mouse
    /// and on a touch screen, at a larger text size: the heights it reckons with are those
    /// the lines are laid out at.
    #[test]
    fn listed_lines_are_as_tall_as_reckoned() {
        let paths = [
            "plan.md",
            "docs/plan.md",
            "\u{5de}\u{5e1}\u{5de}\u{5da}/\u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4} 3.png",
            "図面/\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} e\u{301}te\u{301}.txt",
            "a/very-long-name-that-leaves-no-room-for-the-folder-it-sits-in-2026.txt",
            "just/leaves-the-folder-a-little-room.txt",
        ];
        let entries: Vec<_> = (0..24)
            .map(|i| crate::preview::Entry {
                path: paths[i % paths.len()].into(),
                dir: i % 5 == 3,
                size: if i % 5 == 3 { "" } else { "12 KB" }.into(),
                modified: String::new(),
            })
            .collect();
        let t = app_tokens();
        for (touch, scale) in [(false, 1.0), (true, 1.0), (true, 1.3), (true, 2.0)] {
            crate::system::set_touch_for_test(touch);
            crate::system::set_text_scale_for_test(scale);
            for width in [220.0, 300.0, 520.0] {
                let lines = entries.iter().map(|e| entry_line(t, e, width));
                let lines = iced::widget::column(lines).spacing(LISTED_GAP);
                let all = column![label("24 items", tk::sizes().caption, t.ink_muted), lines]
                    .spacing(tk::SPACE_SM)
                    .width(width);
                let size = Size::new(width, 2_000.0);
                let listed = placed_in(archive_listing(t, &entries, Some(24), width, 0), size);
                let all = placed_in(all.into(), size);
                assert_eq!(listed.len(), all.len());
                for ((a, at), (b, there)) in listed.iter().zip(&all) {
                    // But for the last bit of adding up from another start. (Widths may differ:
                    // a font for a character comes a moment after it is first drawn.)
                    let off = (at.y - there.y).abs();
                    assert!(
                        a == b && at.height == there.height && off < 0.01,
                        "touch {touch}, text {scale}, {width} wide: {a:?} {at:?}, {b:?} {there:?}"
                    );
                }
            }
        }
        crate::system::set_touch_for_test(false);
        crate::system::set_text_scale_for_test(1.0);
    }

    /// A photo taller than wide shows whole, with its size under it; a small picture at its own
    /// size; and one as long as a web page at the box's width, scrolling.
    #[test]
    fn a_photo_shows_whole_in_the_preview() {
        let shown = |w: u32, h: u32| {
            let handle = iced::widget::image::Handle::from_rgba(1, 1, vec![0; 4]);
            let picture = crate::preview::Picture {
                handle,
                width: w,
                height: h,
                full: Some((w, h)),
                system: false,
            };
            let p = Preview {
                ask: crate::preview::Ask::new("/a.jpg".into(), 1, 0, false),
                body: Body::Picture(picture),
                more: false,
            };
            let el = preview_box(app_tokens(), &p, &[], 300.0);
            let texts = placed_in(el, Size::new(300.0, 300.0));
            let (_, size) = texts.iter().find(|(s, _)| s.contains("px")).unwrap();
            size.y + size.height
        };
        let end = 300.0 - crate::lines::PAD_Y;
        assert!((shown(800, 1200) - end).abs() < 1.0, "the box's height");
        assert!(shown(1200, 800) < 260.0, "the box's width");
        assert!(shown(20, 20) < 60.0, "its own size");
        assert!(shown(400, 4000) > 1000.0, "scrolled to");
    }

    /// A preview read further stays where it was scrolled to; another file, of the same kind
    /// and in memory still, starts at its top.
    #[test]
    fn another_files_preview_forgets_where_the_last_was_scrolled() {
        let listing = |path: &str, n: usize| Preview {
            ask: crate::preview::Ask::new(path.into(), 1, 0, false),
            body: Body::Listing {
                entries: vec![
                    crate::preview::Entry {
                        path: "docs/plan.md".into(),
                        dir: false,
                        size: "12 KB".into(),
                        modified: String::new(),
                    };
                    n
                ],
                total: Some(n),
            },
            more: false,
        };
        let t = app_tokens();
        let (a, further, b) = (
            listing("/a.zip", 9),
            listing("/a.zip", 30),
            listing("/b.zip", 9),
        );
        let mut tree = Tree::new(preview_box(t, &a, &[], 300.0).as_widget());
        let before = states(&tree);
        tree.diff(preview_box(t, &further, &[], 300.0).as_widget());
        assert_eq!(lost(&before, &tree), 0);
        tree.diff(preview_box(t, &b, &[], 300.0).as_widget());
        assert!(lost(&before, &tree) > 0);
    }

    /// A long file with every kind of Markdown, and lists with numbers of one to three digits.
    fn long_markdown(n: usize) -> Vec<markdown::Item> {
        let mut text = String::new();
        for i in 0..n {
            text += &format!("# Part {i}\n\nWords that are *many* and wrap `here`. ");
            text += &"More of **them**, and [a link](https://example.com). ".repeat(i % 5);
            text += "\n\n- one\n- two\n\n  under it\n  - deeper\n- [ ] three\n\n";
            text += "> quoted\n> on\n\n```\nlet x = 1;\nlet y = 2;\n```\n\n---\n\n";
            text += "| a | b |\n|---|---|\n| 1 | 2 |\n\n";
            text += &format!("{}. first\n", i * 4);
            text += &"1. next\n".repeat(i * 5);
            text += "\n";
        }
        markdown::parse(&text).collect()
    }

    /// `el` as it stands once drawn, in a pane so high that all of it is in view.
    fn settled(el: &mut El<'_>) -> (Tree, iced::advanced::layout::Node) {
        let mut tree = Tree::new(el.as_widget());
        let all = iced::Rectangle::with_size(Size::new(300.0, 1e6));
        let node = settled_in(&mut tree, el, all);
        (tree, node)
    }

    fn settled_in(
        tree: &mut Tree,
        el: &mut El<'_>,
        view: iced::Rectangle,
    ) -> iced::advanced::layout::Node {
        use iced::advanced::{clipboard, Layout, Shell};
        let r = renderer();
        let limits = iced::advanced::layout::Limits::new(Size::ZERO, Size::new(300.0, 1e6));
        let mut node = el.as_widget_mut().layout(tree, &r, &limits);
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        el.as_widget_mut().update(
            tree,
            &iced::Event::Window(iced::window::Event::RedrawRequested(
                std::time::Instant::now(),
            )),
            Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &r,
            &mut clipboard::Null,
            &mut shell,
            &view,
        );
        shell.revalidate_layout(|| {
            node = el.as_widget_mut().layout(tree, &r, &limits);
        });
        node
    }

    /// The texts of `el`, each with where it is.
    fn placed_all(mut el: El<'_>) -> Vec<(String, iced::Rectangle)> {
        let (mut tree, node) = settled(&mut el);
        texts_at(&mut el, &mut tree, &node, &renderer())
    }

    /// The first 1,200 px of `el`, as RGBA pixels.
    fn painted_all(mut el: El<'_>) -> Vec<u8> {
        use iced::advanced::renderer::{Headless, Style};
        let (tree, node) = settled(&mut el);
        let mut r = renderer();
        el.as_widget().draw(
            &tree,
            &mut r,
            &iced::Theme::Light,
            &Style::default(),
            iced::advanced::Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &iced::Rectangle::with_size(Size::new(300.0, 1200.0)),
        );
        r.screenshot(Size::new(300, 1200), 1.0, iced::Color::WHITE)
    }

    /// A file read as rows is drawn as a column of all of it is, with each text where it is there.
    #[test]
    fn long_previews_show_as_a_column_does() {
        let t = app_tokens();
        let same = |rows: El, all: El| {
            let (rows, all) = (placed_all(rows), placed_all(all));
            assert_eq!(rows.len(), all.len());
            for ((a, at), (b, there)) in rows.iter().zip(&all) {
                let off = (at.y - there.y).abs().max((at.x - there.x).abs());
                // But for the last bits of adding up from another start.
                assert!(a == b && off < 0.1, "{a:?} {at:?}, {b:?} {there:?}");
            }
        };
        let items = long_markdown(25);
        assert!(parts(&items).len() > 25 * 10);
        let settings = prose_sizes(t);
        let rows = || prose(t, &items, 300.0, 0);
        let all = || {
            let all = markdown::view_with(&items, settings, &Prose(t));
            container(all).width(300.0).into()
        };
        same(rows(), all());
        // The lines and grounds that go with the texts, too.
        let (rows, all) = (painted_all(rows()), painted_all(all()));
        let off = rows.iter().zip(&all).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(off <= Some(1), "{off:?}");
    }

    /// Read further, the list gets a hundredth number, and shows as one row.
    #[test]
    fn a_list_that_grows_leaves_no_room_behind() {
        let t = app_tokens();
        let read = |bullets: usize, after: usize| -> Vec<markdown::Item> {
            let text = "words\n\n".repeat(20) + &"1. next\n".repeat(bullets);
            markdown::parse(&(text + "\n" + &"more\n\n".repeat(after))).collect()
        };
        let (first, further) = (read(90, 0), read(300, 60));
        assert_eq!((parts(&first).len(), parts(&further).len()), (110, 81));
        let mut el = prose(t, &first, 300.0, 0);
        let (mut tree, node) = settled(&mut el);
        // Its end is in view, and what is above is as it was laid out.
        let end = iced::Point::new(0.0, node.size().height - 100.0);
        let view = iced::Rectangle::new(end, Size::new(300.0, 100.0));
        settled_in(&mut tree, &mut el, view);
        let high = |mut tree: Tree| {
            let mut el = prose(t, &further, 300.0, 0);
            tree.diff(el.as_widget());
            settled_in(&mut tree, &mut el, view).size().height
        };
        assert_eq!(high(tree), high(Tree::empty()));
    }

    fn app_tokens() -> Tokens {
        App::blank(engine::Engine::new(Vec::new())).tokens
    }
}
