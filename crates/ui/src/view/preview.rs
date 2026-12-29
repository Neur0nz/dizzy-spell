//! What a preview shows, by its kind.

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::path::Path;
use std::rc::Rc;

use super::paper::Paper;
use super::*;
use crate::found::{At, Find, Goal, Marking, To};
use crate::preview::Places;
use crate::select::Look;
use iced::widget::column;

fn hashed(what: &impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    what.hash(&mut h);
    std::hash::Hasher::finish(&h)
}

/// What a preview marks, and where it is to scroll.
#[derive(Clone, Copy)]
pub(crate) struct Marks<'a> {
    pub marking: Marking<'a>,
    /// The match to show.
    pub at: Option<At>,
    /// Goes up as that is another one, or the same is to be shown again.
    pub step: u64,
    /// On a PDF's pages the find line's matches, in place of those the pages came with.
    pub places: Option<&'a Places>,
    /// The entry of a folder whose menu is open.
    pub lit: Option<&'a Path>,
}

/// The file's content in a sunken box that scrolls; reaching its end reads further. What `marks`
/// says is marked, and it scrolls to the match to show.
pub(crate) fn preview_box<'a>(
    t: Tokens,
    p: &'a Preview,
    items: &'a [markdown::Item],
    inner: f32,
    marks: Marks<'a>,
) -> El<'a> {
    let Marks { marking, at, .. } = marks;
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
            // But for the scrollbars, which would lie over its last row and column.
            pad = Padding::ZERO.right(styles::THUMB).bottom(styles::THUMB);
            crate::sheetgrid::grid(&sheet.drawn, t, marking).into()
        }
        // Draws only the lines in view, and scrolls on its own.
        Body::Lines(_) => Space::new().into(),
        Body::Markdown(_) => prose(t, items, width, what, marking),
        Body::Picture(pic) => picture(t, pic, width, f32::INFINITY),
        Body::Pages(pages) => pdf_pages(t, pages, width, what, p.ask.px, marks),
        Body::Doc(blocks) => doc_blocks(t, blocks, width, what, marking),
        Body::Listing { entries, total } => {
            // Its lines light up a little beyond their text.
            pad = pad.horizontal(crate::lines::PAD_X - tk::ROW_PAD);
            listing(t, entries, *total, width, what, marks.lit)
        }
    };
    // Another file starts at its top.
    let file = hashed(&p.ask.path);
    // Other words start it at another match.
    let goal = hashed(&(&p.ask.path, marking.find, marks.step));
    if let Body::Lines(lines) = &p.body {
        let to = (goal, at);
        let sends = crate::lines::Sends {
            need: Message::PreviewLines,
            copy: Message::CopyText,
        };
        let view = crate::lines::view(lines, file, t, marking, to, sends);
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
    let to = at.and_then(|at| match &p.body {
        Body::Sheet(sheet) => Some(To::Spot(sheet.drawn.spot(at.row)?)),
        Body::Doc(_) | Body::Markdown(_) | Body::Pages(_) => Some(To::Row(at)),
        _ => None,
    });
    let goal = to.map(|to| Goal { id: goal, to });
    let scroll = crate::touch::pan(crate::lines::release_ends(scroll, file, goal));
    let lists = match &p.body {
        Body::Markdown(_) => whole_lists(items),
        _ => Vec::new(),
    };
    let (file, head) = match &p.body {
        Body::Sheet(sheet) => (hashed(&(file, sheet.tab)), crate::sheetgrid::HEAD),
        _ => (file, iced::Size::ZERO),
    };
    let area = crate::select::area(scroll, (file, lists), head, Message::CopyText);
    let framed = sunken(t, area);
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
            let whole = data::shown(name);
            let name = fit_text(&whole, 140.0, tk::sizes().caption);
            let cut = (name != whole).then_some(whole);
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
            tabs = tabs.push(whole_over(t, tab, cut));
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
/// the last one. Those not drawn yet are blank, and asked for as they come near the view.
fn pdf_pages<'a>(
    t: Tokens,
    pages: &'a crate::preview::Pages,
    width: f32,
    what: u64,
    px: u32,
    marks: Marks<'a>,
) -> El<'a> {
    let high = move |i: usize| pages.height(i) * width;
    let page = move |i: usize| {
        let sheet = container(Space::new()).width(width).height(high(i));
        let drawn = pages.page(i).and_then(|p| Some((p, p.image.clone()?)));
        let Some((p, image)) = drawn else {
            return sheet.style(styles::page_frame(t)).into();
        };
        let image = iced::widget::image(image)
            .width(width)
            .height(high(i))
            .content_fit(iced::ContentFit::Fill)
            .filter_method(iced::widget::image::FilterMethod::Linear);
        let on = marks.marking.on_row(i);
        let boxes: Vec<_> = match marks.places {
            Some(places) => places
                .on_page(i)
                .map(|(spot, nth)| (spot, Some(nth) == on))
                .collect(),
            None => p.marks.iter().map(|&spot| (spot, false)).collect(),
        };
        let paper = Paper {
            t,
            page: i,
            marks: boxes,
            text: p.text.clone(),
        };
        let page = iced::widget::stack![image, El::new(paper)];
        container(page).style(styles::page_frame(t)).into()
    };
    let total = pages.total();
    let drawn: Vec<usize> = pages.drawn.iter().map(|p| p.index).collect();
    let near = move |first: usize, last: usize| {
        // One more on either side, for scrolling on.
        let around = Message::PreviewLines(first.saturating_sub(1), (last + 1).min(total - 1));
        (!pages.has(first, last)).then_some(around)
    };
    let have = hashed(&(px, drawn));
    let shown = crate::tall::rows_loaded(what, total, tk::SPACE_MD, high, page, have, near);
    let caption = counted(total as u64, "page");
    column![shown, label(caption, tk::sizes().caption, t.ink_muted)]
        .spacing(tk::SPACE_MD)
        .width(width)
        .into()
}

/// A document's text: headings larger and semibold, list items bulleted and indented, table
/// rows with their cells split by a bar, and a rule where each slide starts.
fn doc_blocks<'a>(
    t: Tokens,
    blocks: &'a [crate::preview::Block],
    width: f32,
    what: u64,
    marking: Marking<'a>,
) -> El<'a> {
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
        let look = Look {
            size: size.into(),
            line_height: 1.4.into(),
            wrapping: Wrapping::WordOrGlyph,
        };
        let spans = marking.find.mark(t, spans, marking.on_row(i)).0;
        let para = crate::select::text(spans, look, (i, 0), t, None);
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
            _ => para,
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

/// What an archive or a folder holds, a line an entry, with the count above. The lines look as the
/// results do. Only those in view are made: there may be thousands. The text is `width` wide, and
/// the lines `tk::ROW_PAD` wider on either side. That of `lit` is lit.
fn listing<'a>(
    t: Tokens,
    entries: &'a [crate::preview::Entry],
    total: Option<usize>,
    width: f32,
    what: u64,
    lit: Option<&'a Path>,
) -> El<'a> {
    let head = match total {
        Some(1) => "1 item".to_string(),
        Some(n) => format!("{} items", group(n as u64)),
        None => format!("{}+ items", group(entries.len() as u64)),
    };
    let head = label(head, tk::sizes().caption, t.ink_muted);
    let col = column![container(head).padding([0.0, tk::ROW_PAD])]
        .spacing(tk::SPACE_SM)
        .width(width + 2.0 * tk::ROW_PAD);
    if entries.is_empty() {
        return col.into();
    }
    let files = entries.iter().any(|e| e.file.is_some());
    let (high, dates) = (listed_height(files), Dates::that_fit(width));
    let line = move |i: usize| entry_line(t, &entries[i], width, high, dates, lit);
    let lines = crate::tall::rows(what, entries.len(), 0.0, move |_| high, line);
    col.push(lines).into()
}

/// How high a listed entry is: a result row with a mouse. On a touch screen it has a finger's
/// height where it is one of the `files` a tap opens, else the same air around its text.
fn listed_height(files: bool) -> f32 {
    if files && crate::system::touch() {
        return tk::sizes().row;
    }
    tk::ROW + tk::line(tk::sizes().body) - tk::line(tk::BODY)
}

/// The room for a listed entry's size.
fn size_w() -> f32 {
    (SIZE_W * tk::table_unit()).ceil()
}

/// How a listing has its dates, all in one form.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Dates {
    Long,
    Short,
    No,
}

impl Dates {
    /// As long as leaves a name the least it has in the results before a column of them drops.
    fn that_fit(width: f32) -> Dates {
        let least = appcore::columns::NAME_TIGHT * tk::table_unit();
        let fits = |d: &Dates| plain_room(width, [size_w(), d.width()]) >= least;
        [Dates::Long, Dates::Short]
            .into_iter()
            .find(fits)
            .unwrap_or(Dates::No)
    }

    fn width(self) -> f32 {
        match self {
            Dates::Long => long_date(tk::sizes()),
            Dates::Short => short_date(tk::sizes()),
            Dates::No => 0.0,
        }
    }

    fn words(self, at: Option<i64>) -> String {
        let words = match self {
            Dates::Long => data::when,
            _ => data::when_short,
        };
        at.map(words).unwrap_or_default()
    }
}

/// An entry's line: its name, the folder of the archive it sits in, its size, and when it was
/// modified where `dates` has room for that. One on the disk can be opened, and has a menu.
fn entry_line<'a>(
    t: Tokens,
    e: &'a crate::preview::Entry,
    width: f32,
    high: f32,
    dates: Dates,
    lit: Option<&Path>,
) -> El<'a> {
    let (folder, name) = e.path.rsplit_once('/').unwrap_or(("", &e.path));
    let ext = ext_of(name.as_ref());
    let mut ends = vec![(e.size.as_str().into(), size_w())];
    if dates != Dates::No {
        ends.push((dates.words(e.modified).into(), dates.width()));
    }
    let line = Plain {
        icon: match &e.file {
            Some(file) => file_icon(t, file, e.dir, &ext),
            None => type_icon(t, e.dir, &ext),
        },
        name,
        font: sans(),
        place: match folder {
            "" => Place::Nothing,
            _ => Place::Folder(folder),
        },
        ends,
    };
    let line = plain_row(t, line, width);
    let Some(file) = &e.file else {
        return container(line)
            .padding([0.0, tk::ROW_PAD])
            .center_y(high)
            .into();
    };
    let on = lit == Some(file.as_path());
    let line = button(mid(line))
        .height(high)
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press(Message::ListedClick(file.clone(), e.dir))
        .flat_row(t, tk::RADIUS_MD, on);
    let line = crate::a11y::line(line, Role::ListItem, on, "");
    mouse_area(line)
        .on_right_press(Message::ListedMenu(file.clone(), e.dir))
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

/// Which rows of `items` are a list whole.
fn whole_lists(items: &[markdown::Item]) -> Vec<usize> {
    let whole = |part: &Part| matches!(part, Part::Item(_, markdown::Item::List { .. }));
    let parts = parts(items).into_iter().enumerate();
    parts.filter(|(_, p)| whole(p)).map(|(i, _)| i).collect()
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
fn prose<'a>(
    t: Tokens,
    items: &'a [markdown::Item],
    width: f32,
    what: u64,
    marking: Marking<'a>,
) -> El<'a> {
    let parts = parts(items);
    let n = parts.len();
    // Read further, a list may get numbers that want more room, and be one row from then on: the
    // rows after it are others.
    let what = hashed(&(what, whole_lists(items)));
    let part = move |i: usize| {
        let on = marking.on_row(i);
        part(t, (i, parts[i]), marking.find.clone(), on, None)
    };
    container(crate::tall::blocks(what, n, part))
        .width(width)
        .into()
}

/// Row `row` of Markdown, with what `find` finds marked, match `on` of the row as the current one;
/// `seen` is told of its texts as they come.
fn part<'a>(
    t: Tokens,
    (row, part): (usize, Part<'a>),
    find: Find,
    on: Option<usize>,
    seen: Option<Rc<RefCell<Seen>>>,
) -> El<'a> {
    let settings = prose_sizes(t);
    let prose = Prose {
        t,
        row,
        texts: Cell::new(0),
        find,
        on,
        past: Cell::new(0),
        seen,
    };
    let spacing = settings.spacing.0;
    let below = |item: usize| if item == 0 { 0.0 } else { spacing };
    match part {
        Part::Item(i, item) => under(below(i), markdown::item(&prose, settings, item, i)),
        Part::Bullet {
            item,
            start,
            bullets,
            at,
        } => {
            let gap = if at == 0 { below(item) } else { spacing * 0.75 };
            let bullet = &bullets[at..=at];
            let bullet = match start {
                None => markdown::unordered_list(&prose, settings, bullet),
                Some(n) => markdown::ordered_list(&prose, settings, n + at as u64, bullet),
            };
            under(gap, bullet)
        }
    }
}

/// How far the texts of a row went, about, and how far it was to each match.
#[derive(Default)]
struct Seen {
    all: usize,
    hits: Vec<usize>,
    /// The texts.
    texts: Vec<String>,
}

impl Seen {
    /// A text that starts a line comes next.
    fn add(&mut self, text: String, hits: Vec<(usize, usize)>) {
        self.hits.extend(hits.iter().map(|(at, _)| self.all + at));
        self.all += text.len().max(40);
        self.texts.push(text);
    }
}

/// Where the matches in Markdown are. How the texts lie in a row, a table's or a quote's, only the
/// row made of them knows.
pub(crate) fn all_in_markdown<'a>(
    items: &'a [markdown::Item],
    find: &'a Find,
) -> impl Iterator<Item = At> + 'a {
    let rows = parts(items).into_iter().enumerate();
    rows.flat_map(move |(row, p)| {
        let seen = Rc::new(RefCell::default());
        let row = (row, p);
        drop(part(tk::LIGHT, row, find.clone(), None, Some(seen.clone())));
        let (Seen { all, hits, .. }, (row, _)) = (seen.take(), row);
        let hits = hits.into_iter().enumerate();
        hits.map(move |(nth, at)| {
            let part = at as f32 / all.max(1) as f32;
            At { row, part, nth }
        })
    })
}

/// The texts of rows `rows` of Markdown, each with its row and which it is there, as they are
/// selected by.
pub(crate) fn texts_in_markdown(
    items: &[markdown::Item],
    rows: std::ops::RangeInclusive<usize>,
) -> impl Iterator<Item = (usize, usize, String)> + '_ {
    let all = parts(items).into_iter().enumerate();
    let rows = all.filter(move |(row, _)| rows.contains(row));
    rows.flat_map(|row| {
        let seen = Rc::new(RefCell::default());
        drop(part(
            tk::LIGHT,
            row,
            Find::default(),
            None,
            Some(seen.clone()),
        ));
        let texts = seen.take().texts.into_iter().enumerate();
        texts.map(move |(nth, text)| (row.0, nth, text))
    })
}

/// How the preview shows Markdown: as Iced's default does, but headings in semibold, so
/// they read as headings and not only as larger text, code on a sunken block in the mono
/// face, and a picture as its description (none is fetched).
struct Prose {
    t: Tokens,
    /// The row, and how many texts it had so far.
    row: usize,
    texts: Cell<usize>,
    find: Find,
    /// Which match of the row is the current one, and how many were in its texts so far.
    on: Option<usize>,
    past: Cell<usize>,
    seen: Option<Rc<RefCell<Seen>>>,
}

impl Prose {
    /// `spans`, a line or a paragraph, with the matches marked.
    fn marked(
        &self,
        spans: Vec<Span<'static, markdown::Uri>>,
    ) -> Vec<Span<'static, markdown::Uri>> {
        if let Some(seen) = &self.seen {
            let text: String = spans.iter().map(|s| &*s.text).collect();
            let hits = self.find.all(&text);
            seen.borrow_mut().add(text, hits);
        }
        let past = self.past.get();
        let on = self.on.and_then(|on| on.checked_sub(past));
        let (spans, hits) = self.find.mark(self.t, spans, on);
        self.past.set(past + hits);
        spans
    }

    /// The same as a text that can be selected and its links clicked.
    fn text<'a>(&self, spans: Vec<Span<'static, markdown::Uri>>, size: iced::Pixels) -> El<'a> {
        let look = Look {
            size,
            line_height: Default::default(),
            wrapping: Default::default(),
        };
        let nth = self.texts.get();
        self.texts.set(nth + 1);
        let link: fn(markdown::Uri) -> Message = <Self as markdown::Viewer<Message>>::on_link_click;
        crate::select::text(
            self.marked(spans),
            look,
            (self.row, nth),
            self.t,
            Some(link),
        )
    }
}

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

    fn paragraph(&self, settings: markdown::Settings, text: &markdown::Text) -> El<'a> {
        let spans = text.spans(settings.style).to_vec();
        self.text(spans, settings.text_size)
    }

    fn code_block(
        &self,
        settings: markdown::Settings,
        _: Option<&'a str>,
        _: &'a str,
        lines: &'a [markdown::Text],
    ) -> El<'a> {
        let t = self.t;
        let lines = lines
            .iter()
            .map(|line| self.text(in_font(line, settings, crate::MONO), settings.code_size));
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
        let muted = |s: Span<'static, _>| s.color(self.t.ink_muted);
        let spans = in_font(alt, settings, sans()).into_iter().map(muted);
        self.text(spans.collect(), settings.text_size)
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
        under(top, self.text(spans, size))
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
            modified: None,
            file: None,
        };
        let entries = [entry(&long), entry("docs/plan.md")];
        let el = listing(app_tokens(), &entries, Some(2), 300.0, 0, None);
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
        let entries = |files: bool| -> Vec<_> {
            let entry = |i: usize| crate::preview::Entry {
                path: paths[i % paths.len()].into(),
                dir: i % 5 == 3,
                size: if i % 5 == 3 { "" } else { "12 KB" }.into(),
                modified: None,
                file: files.then(|| paths[i % paths.len()].into()),
            };
            (0..12).map(entry).collect()
        };
        // In an archive, and on the disk, where a finger may tap them.
        let all_entries = [entries(false), entries(true)];
        let t = app_tokens();
        for (touch, scale) in [(false, 1.0), (true, 1.0), (true, 1.3), (true, 2.0)] {
            crate::system::set_touch_for_test(touch);
            crate::system::set_text_scale_for_test(scale);
            let widths = [220.0, 300.0, 520.0].into_iter();
            for (width, entries) in widths.flat_map(|w| all_entries.each_ref().map(|e| (w, e))) {
                let dates = Dates::that_fit(width);
                let high = listed_height(entries[0].file.is_some());
                let lines = entries.iter();
                let lines = lines.map(|e| entry_line(t, e, width, high, dates, None));
                let lines = iced::widget::column(lines);
                let all = column![label("12 items", tk::sizes().caption, t.ink_muted), lines]
                    .spacing(tk::SPACE_SM)
                    .width(width + 2.0 * tk::ROW_PAD);
                let size = Size::new(width + 2.0 * tk::ROW_PAD, 2_000.0);
                let listed = placed_in(listing(t, entries, Some(12), width, 0, None), size);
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

    /// The entries of a folder look as the results do: as high, with the icon and the name as
    /// large and in the same places.
    #[test]
    fn a_listed_line_is_laid_out_as_a_result_is() {
        let t = app_tokens();
        let (item, width) = (item("plan.md", "/d", ""), 600.0);
        let entry = crate::preview::Entry {
            path: item.name.clone(),
            dir: false,
            size: item.size.clone(),
            modified: None,
            file: Some("/d/plan.md".into()),
        };
        let row = result_row(t, &item, 0, false, width, false);
        let row = lay(row, width + 2.0 * tk::ROW_PAD);
        let line = entry_line(t, &entry, width, listed_height(true), Dates::No, None);
        let line = lay(line, width + 2.0 * tk::ROW_PAD);
        assert_eq!(line.size().height, row.size().height);

        let [icon, lines] = cells(&row) else {
            panic!("an icon and its lines: {row:?}")
        };
        let [own_icon, own_name, _, size] = cells(&line) else {
            panic!("an icon, a name, a place and a size: {line:?}")
        };
        assert_eq!(own_icon.bounds(), icon.bounds());
        assert_eq!(own_name.bounds().x, lines.bounds().x);
        assert_eq!(own_name.size().height, lines.size().height);
        assert_eq!(size.bounds().x + size.size().width, width);
    }

    /// The pane as it opens has no room for a date beside a name; one made wider has the short
    /// one, then the long.
    #[test]
    fn a_listing_has_dates_where_names_keep_their_room() {
        let forms = [300.0, tk::PANE, 480.0, 700.0].map(Dates::that_fit);
        assert_eq!(forms, [Dates::No, Dates::No, Dates::Short, Dates::Long]);
        let entry = crate::preview::Entry {
            path: "plan.md".into(),
            dir: false,
            size: "12 KB".into(),
            modified: Some(1_700_000_000),
            file: None,
        };
        let shown = |width: f32| {
            let el = listing(
                app_tokens(),
                std::slice::from_ref(&entry),
                Some(1),
                width,
                0,
                None,
            );
            let texts = placed_in(el, Size::new(width, 100.0));
            texts.iter().any(|(s, _)| s.contains("Nov 2023"))
        };
        assert!(!shown(300.0) && shown(480.0) && shown(700.0));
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
            let ask = crate::preview::Ask::new("/a.jpg".into(), 1, 0, false);
            let p = Preview::of(ask, Body::Picture(picture));
            let el = preview_box(app_tokens(), &p, &[], 300.0, plain(&p));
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
        let listing = |path: &str, n: usize| {
            let ask = crate::preview::Ask::new(path.into(), 1, 0, false);
            let listing = Body::Listing {
                entries: vec![
                    crate::preview::Entry {
                        path: "docs/plan.md".into(),
                        dir: false,
                        size: "12 KB".into(),
                        modified: None,
                        file: None,
                    };
                    n
                ],
                total: Some(n),
            };
            Preview::of(ask, listing)
        };
        let t = app_tokens();
        let (a, further, b) = (
            listing("/a.zip", 9),
            listing("/a.zip", 30),
            listing("/b.zip", 9),
        );
        let mut tree = Tree::new(preview_box(t, &a, &[], 300.0, plain(&a)).as_widget());
        let before = states(&tree);
        tree.diff(preview_box(t, &further, &[], 300.0, plain(&further)).as_widget());
        assert_eq!(lost(&before, &tree), 0);
        tree.diff(preview_box(t, &b, &[], 300.0, plain(&b)).as_widget());
        assert!(lost(&before, &tree) > 0);
    }

    /// The marks of a preview without a find line.
    fn plain(p: &Preview) -> Marks<'_> {
        Marks {
            marking: Marking::of(&p.ask.find),
            at: p.at,
            step: 0,
            places: None,
            lit: None,
        }
    }

    /// From where to where the first frame of `p`'s preview has the colour `mark`, if there is
    /// ink on it, and what it asked for.
    fn marked(p: &Preview, mark: Color) -> (Option<(usize, usize)>, Vec<Message>) {
        use iced::advanced::renderer::{Headless, Style};
        use iced::advanced::{clipboard, Layout, Shell};
        let size = Size::new(300.0, 400.0);
        let items = match &p.body {
            Body::Markdown(md) => md.take(),
            _ => Default::default(),
        };
        let mut el = preview_box(tk::LIGHT, p, &items, size.width, plain(p));
        let mut r = renderer();
        let limits = iced::advanced::layout::Limits::new(Size::ZERO, size);
        let mut tree = Tree::new(el.as_widget());
        let mut node = el.as_widget_mut().layout(&mut tree, &r, &limits);
        let window = iced::Rectangle::with_size(size);
        let mut messages = Vec::new();
        // As iced has it: the event again while the layout changes.
        for _ in 0..3 {
            let now = std::time::Instant::now();
            let mut shell = Shell::new(&mut messages);
            el.as_widget_mut().update(
                &mut tree,
                &iced::Event::Window(iced::window::Event::RedrawRequested(now)),
                Layout::new(&node),
                iced::mouse::Cursor::Unavailable,
                &r,
                &mut clipboard::Null,
                &mut shell,
                &window,
            );
            if !shell.is_layout_invalid() {
                break;
            }
            node = el.as_widget_mut().layout(&mut tree, &r, &limits);
        }
        el.as_widget().draw(
            &tree,
            &mut r,
            &iced::Theme::Light,
            &Style::default(),
            Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &window,
        );
        let pixels = r.screenshot(Size::new(300, 400), 1.0, Color::WHITE);
        let mark = mark.into_rgba8();
        let is = |px: &[u8]| (0..3).all(|k| px[k].abs_diff(mark[k]) <= 2);
        let rows = pixels.chunks(4 * 300).enumerate();
        let mut inked = false;
        let mut marked = rows.filter(|(_, row)| {
            let px: Vec<&[u8]> = row.chunks(4).collect();
            let from = px.iter().position(|px| is(px)).unwrap_or(0);
            let to = px.iter().rposition(|px| is(px)).unwrap_or(0);
            let many = px.iter().filter(|px| is(px)).count() >= 3;
            let dark = |px: &&[u8]| px[..3].iter().all(|&c| c < 170);
            inked |= many && px[from..=to].iter().any(dark);
            many
        });
        let first = marked.next().map(|(y, _)| y);
        let last = marked.last().map(|(y, _)| y);
        (first.zip(last).filter(|_| inked), messages)
    }

    /// The first frame of every kind of preview has the first match in view, marked, however far
    /// down the file it is.
    #[test]
    fn a_preview_opens_at_the_words_that_found_its_file() {
        let d = testkit::TempDir::new();
        let more = |s: &str, n: usize, hit: &str| s.repeat(n) + hit + &s.repeat(60);
        let long = "words that wrap in a pane as narrow as this one is, twice or so\n\n";
        let code = more("let x = 1;\n", 300, "let annual_budget = 2;\n");
        for (name, text) in [
            ("a.txt", more("nothing\n", 5_000, "the annual\nbudget\n")),
            ("a.rs", more("let x = 1;\n", 700, "// annual budget\n")),
            ("a.csv", more("1,2\n", 700, "\"The annual budget\",3\n")),
            ("a.md", more(long, 300, "# The **annual** budget\n")),
            ("list.md", more("1. next\n", 700, "1. annual budget\n")),
            ("code.md", format!("```\n{}```\n", code.replace('_', " "))),
        ] {
            std::fs::write(d.join(name), text).unwrap();
        }
        let says = |i| if i == 37 { "annual budget" } else { "" };
        crate::preview::tests::pdf_saying(&d.join("a.pdf"), 60, says);
        let (ink, paper) = (styles::PAGE_MARK, 1.0 - styles::PAGE_MARK.a);
        let over = |c: f32| c * ink.a + paper;
        let on_paper = Color::from_rgb(over(ink.r), over(ink.g), over(ink.b));
        let find = Find::new(&["annual budget".into()]);
        for name in [
            "a.txt", "a.rs", "a.csv", "a.md", "list.md", "code.md", "a.pdf",
        ] {
            let ask = crate::preview::Ask::new(d.join(name), 1, 0, false).sized(300.0, 1.0);
            let shown = |ask| crate::preview::Previews::default().show(ask);
            let colour = match name {
                "a.pdf" => on_paper,
                _ => tk::LIGHT.match_bg,
            };
            let p = shown(ask.clone().finding(find.clone()));
            let (at, asked) = marked(&p, colour);
            let asked = asked.iter().any(|m| matches!(m, Message::PreviewLines(..)));
            assert!(!asked, "{name}: what it opens at is there");
            let (top, foot) = at.unwrap_or_else(|| panic!("{name}: no mark"));
            assert!(top > 40 && foot < 380, "{name}: {top} to {foot}");
            let (at, _) = marked(&shown(ask), colour);
            assert_eq!(at, None, "{name}: found by its name");
        }
    }

    /// Pages in view that are not drawn are asked for, also where all of them fit the pane.
    #[test]
    fn a_pdf_asks_for_the_pages_in_view() {
        let page = |index| crate::preview::Page {
            index,
            image: None,
            width: 0,
            height: 0,
            marks: Default::default(),
            text: None,
        };
        let asked = |drawn: usize, high: f32| {
            let pages = crate::preview::Pages {
                ends: (1..=5).map(|i| i as f32 * high).collect(),
                drawn: (0..drawn).map(page).collect(),
            };
            let ask = crate::preview::Ask::new("/a.pdf".into(), 1, 0, false);
            let (_, asked) = marked(&Preview::of(ask, Body::Pages(pages)), Color::BLACK);
            let pages = asked.iter().filter_map(|m| match m {
                Message::PreviewLines(first, last) => Some((*first, *last)),
                _ => None,
            });
            pages.collect::<Vec<_>>()
        };
        assert_eq!(asked(2, 0.2), [(0, 4)]);
        assert_eq!(asked(5, 0.2), []);
        assert_eq!(asked(2, 5.0), []);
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
        let none = Find::default();
        let prose_all = Prose {
            row: 0,
            texts: Cell::new(0),
            t,
            find: none.clone(),
            on: None,
            past: Cell::new(0),
            seen: None,
        };
        let rows = || prose(t, &items, 300.0, 0, Marking::of(&none));
        let all = || {
            let all = markdown::view_with(&items, settings, &prose_all);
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
        let none = Find::default();
        let mut el = prose(t, &first, 300.0, 0, Marking::of(&none));
        let (mut tree, node) = settled(&mut el);
        // Its end is in view, and what is above is as it was laid out.
        let end = iced::Point::new(0.0, node.size().height - 100.0);
        let view = iced::Rectangle::new(end, Size::new(300.0, 100.0));
        settled_in(&mut tree, &mut el, view);
        let high = |mut tree: Tree| {
            let mut el = prose(t, &further, 300.0, 0, Marking::of(&none));
            tree.diff(el.as_widget());
            settled_in(&mut tree, &mut el, view).size().height
        };
        assert_eq!(high(tree), high(Tree::empty()));
    }

    fn app_tokens() -> Tokens {
        App::blank(engine::Engine::new(Vec::new())).tokens
    }
}
