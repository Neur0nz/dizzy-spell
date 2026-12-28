//! The small parts every screen is made of: text that is cut to fit, buttons, key names, tips.

use super::*;
use iced::widget::column;
use iced::widget::responsive;
use std::borrow::Cow;
use std::path::Path;

/// Small glyphs: chevrons, a filter's cross, the status dot.
pub(crate) const MARK: f32 = 8.0;

pub(crate) fn fill<'a>(content: impl Into<El<'a>>, c: Color) -> container::Container<'a, Message> {
    container(content).style(styles::solid(c))
}

pub(crate) fn label<'a>(s: impl text::IntoFragment<'a>, size: f32, c: Color) -> text::Text<'a> {
    text(s)
        .size(size)
        .color(c)
        .font(sans())
        .wrapping(Wrapping::None)
}

pub(crate) fn mono<'a>(s: impl text::IntoFragment<'a>, c: Color) -> text::Text<'a> {
    text(s)
        .size(tk::CAPTION)
        .color(c)
        .font(MONO)
        .wrapping(Wrapping::None)
}

pub(crate) fn icon<'a>(h: svg::Handle, size: f32) -> El<'a> {
    svg(h).width(size).height(size).into()
}

/// An entry's icon: the system's, once read (see `fileicons`), our own by type until then.
pub(crate) fn file_icon<'a>(t: Tokens, path: &Path, is_dir: bool, ext: &str) -> El<'a> {
    drawn_icon(t, fileicons::get(path, is_dir, ext), is_dir, ext)
}

/// The same for an entry that is no file on the disk: its type's.
pub(crate) fn type_icon<'a>(t: Tokens, is_dir: bool, ext: &str) -> El<'a> {
    drawn_icon(t, fileicons::of_type(is_dir, ext), is_dir, ext)
}

fn drawn_icon<'a>(t: Tokens, read: Option<Native>, is_dir: bool, ext: &str) -> El<'a> {
    let size = tk::sizes().icon;
    match read.and_then(|i| i.on(t.dark)) {
        Some(Native::Raster(h)) => iced::widget::image(h).width(size).height(size).into(),
        Some(Native::Vector(h)) => icon(h, size),
        Some(Native::Pale(_)) | None => icon(icons::file(is_dir, ext, t.dark), size),
    }
}

/// Vertically centre content inside a fixed-height control.
pub(crate) fn mid<'a>(c: impl Into<El<'a>>) -> El<'a> {
    container(c)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .into()
}

pub(crate) fn hfill() -> Space {
    Space::new().width(Length::Fill)
}

pub(crate) fn hline<'a>(c: Color, h: f32) -> El<'a> {
    fill(Space::new().height(h).width(Length::Fill), c).into()
}

/// How wide `c` is in IBM Plex Sans, in em. For printable ASCII, the wider of the regular
/// and semibold advances (a match is semibold in every row), from the fonts in `fonts/`,
/// without kerning, which only narrows. For the rest, a guess at what a fallback font draws:
/// 1.25em for emoji and pictographs (Noto Color Emoji advances 1.245em), 1em for wide East
/// Asian characters, Control Pictures (`data::shown`) and U+FFFD, nothing for combining marks,
/// joiners and variation selectors, which sit on the character before them, and 0.65em
/// otherwise.
fn sans_em(c: char) -> f32 {
    #[rustfmt::skip]
    const ASCII: [u16; 95] = [
        236, 309, 471, 713, 600, 960, 713, 260, 337, 337, 556, 600, 298, 402, 298, 437,
        600, 600, 600, 600, 600, 600, 600, 600, 600, 600, 318, 318, 600, 600, 600, 493,
        899, 672, 663, 642, 689, 600, 577, 712, 719, 423, 545, 678, 521, 816, 719, 712,
        641, 712, 664, 611, 580, 690, 638, 949, 655, 632, 599, 329, 437, 329, 600, 565,
        600, 559, 600, 513, 600, 558, 350, 545, 588, 276, 276, 562, 294, 888, 588, 563,
        600, 600, 393, 499, 374, 588, 524, 819, 544, 524, 502, 363, 376, 363, 600,
    ];
    match c as u32 {
        u @ 0x20..=0x7e => f32::from(ASCII[u as usize - 0x20]) / 1000.0,
        0x2026 => 0.868,
        // Combining marks (Latin, Hebrew points, Arabic harakat and Quranic marks, the
        // extended and supplement blocks, marks for symbols, half marks), Hangul vowel and
        // final jamo, zero-width space and joiners, variation selectors.
        0x0300..=0x036f
        | 0x0591..=0x05bd
        | 0x05bf
        | 0x05c1..=0x05c2
        | 0x05c4..=0x05c5
        | 0x05c7
        | 0x064b..=0x065f
        | 0x0670
        | 0x06d6..=0x06dc
        | 0x06df..=0x06e4
        | 0x06e7..=0x06e8
        | 0x06ea..=0x06ed
        | 0x1160..=0x11ff
        | 0x1ab0..=0x1aff
        | 0x1dc0..=0x1dff
        | 0x200b..=0x200d
        | 0x20d0..=0x20ff
        | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f
        | 0xe0100..=0xe01ef => 0.0,
        0x1f000..=0x1faff | 0x2300..=0x23ff | 0x2600..=0x27bf | 0x2b00..=0x2bff => 1.25,
        0x1100..=0x115f
        | 0x2400..=0x243f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0xfffd
        | 0x20000..=0x3fffd => 1.0,
        _ => 0.65,
    }
}

/// The estimated width of `s` in IBM Plex Sans at `size`.
pub(crate) fn sans_width(s: &str, size: f32) -> f32 {
    s.chars().map(sans_em).sum::<f32>() * size
}

/// `name` cut to fit `room` pixels at `size` by `sans_width`, its `hits` marked: the longest
/// cut (see `fit::name_in`) whose estimated width fits, or the five-cluster floor.
pub(crate) fn fit_name(
    name: &str,
    hits: &[(usize, usize)],
    room: f32,
    size: f32,
) -> Vec<fit::Piece> {
    fit::name_in(name, hits, room, |g| sans_width(g, size))
}

/// `s` cut in the middle to fit `room` pixels at `size`, as one string.
pub(crate) fn fit_text(s: &str, room: f32, size: f32) -> String {
    // Most fit, and an entry's view asks this of several texts.
    if fit::fits(s, room, |g| sans_width(g, size)) {
        return s.to_string();
    }
    fit_name(s, &[], room, size)
        .into_iter()
        .map(|p| p.text)
        .collect()
}

/// `s` in lines that each fit `room` pixels at `size` by `sans_width`, broken between words, and
/// within one that fits no line, as a path may: for text whose height must be known before it is
/// laid out.
pub(crate) fn wrap_text(s: &str, room: f32, size: f32) -> Vec<String> {
    let fits = |line: &str| sans_width(line, size) <= room;
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in s.split_whitespace() {
        if !line.is_empty() {
            if fits(word) && !fits(&format!("{line} {word}")) {
                lines.push(std::mem::take(&mut line));
            } else {
                line.push(' ');
            }
        }
        for g in word.graphemes(true) {
            if !line.is_empty() && !fits(&format!("{line}{g}")) {
                lines.push(std::mem::take(&mut line).trim_end().into());
            }
            line.push_str(g);
        }
    }
    lines.extend(Some(line).filter(|line| !line.is_empty()));
    lines
}

/// Where a text too long for its room is cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cut {
    /// A name: its middle goes, its start and extension stay.
    Middle,
    /// A path: its start goes, the nearest folders stay.
    Start,
    /// A sentence or a list: its end goes.
    End,
}

/// `s` cut to fit `room` pixels by `width`, or whole where it fits.
pub(crate) fn cut_text(s: &str, room: f32, cut: Cut, width: impl Fn(&str) -> f32) -> String {
    if width(s) <= room {
        return s.to_string();
    }
    match cut {
        Cut::Middle => fit::name_in(s, &[], room, width)
            .into_iter()
            .map(|p| p.text)
            .collect(),
        Cut::Start => fit::folder_in(s, room, width),
        Cut::End => {
            let mut left = room - width("…");
            let mut end = 0;
            for (at, g) in s.grapheme_indices(true) {
                left -= width(g);
                if left < 0.0 {
                    break;
                }
                end = at + g.len();
            }
            format!("{}…", s[..end].trim_end())
        }
    }
}

/// `words` on one line in at most `room` pixels: whole where they fit, or else cut with an
/// ellipsis, and whole in a tooltip. `mono` sets them in the fixed-width face.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cut_label<'a>(
    t: Tokens,
    words: &str,
    size: f32,
    ink: Color,
    mono: bool,
    room: f32,
    cut: Cut,
    at: tooltip::Position,
) -> El<'a> {
    let whole = data::shown(words);
    let drawn = cut_text(&whole, room, cut, |s| {
        if mono {
            s.chars().map(|c| sans_em(c).max(MONO_EM)).sum::<f32>() * size
        } else {
            sans_width(s, size)
        }
    });
    let is_cut = drawn != whole;
    // A path reads left to right, folder by folder (see `data::ltr_path`).
    let order = |s: String| match cut {
        Cut::Start => data::ltr_path(&s).into_owned(),
        _ => s,
    };
    let line = label(order(drawn), size, ink).font(if mono { MONO } else { sans() });
    // Clipped too, for a script whose width the estimate falls short of.
    let line = container(line).max_width(room.max(0.0)).clip(true);
    if is_cut {
        let whole = whole.into_owned();
        // A screen reader reads all of it, not the cut words.
        let line = crate::a11y::named(line, Role::Label, whole.clone());
        tip(t, line, order(whole), at)
    } else {
        line.into()
    }
}

/// `cut_label` in whatever room the layout leaves it, all of which it takes.
pub(crate) fn cut_to_fit<'a>(
    t: Tokens,
    words: String,
    size: f32,
    ink: Color,
    cut: Cut,
    at: tooltip::Position,
) -> El<'a> {
    responsive(move |room| cut_label(t, &words, size, ink, false, room.width, cut, at))
        .height(tk::line(size))
        .into()
}

/// A folder for a clipped slot `room` pixels wide, at the caption size: cut at the start to
/// fit by `sans_width`, and drawn from the slot's end. Where the estimate is short (a script
/// it guesses at), the clip then takes the start, beside the ellipsis, and the nearest
/// folders stay. A folder that fits starts at the slot's start, as any label does. One that is
/// cut is whole in its tooltip.
pub(crate) fn folder_label<'a>(
    t: Tokens,
    folder: impl Into<Cow<'a, str>>,
    room: f32,
    ink: Color,
) -> El<'a> {
    let folder = folder.into();
    let size = tk::sizes().caption;
    let fitted = fit::folder_in(&folder, room, |g| sans_width(g, size));
    let whole = (fitted != folder).then(|| path_shown(folder));
    let fitted = data::ltr_path(&fitted).into_owned();
    let line = label(fitted, size, ink).align_x(iced::alignment::Horizontal::Right);
    whole_over(t, line, whole)
}

/// `data::ltr_path` of a path that may be borrowed for longer.
fn path_shown(path: Cow<'_, str>) -> Cow<'_, str> {
    match path {
        Cow::Borrowed(path) => data::ltr_path(path),
        Cow::Owned(path) => data::ltr_path(&path).into_owned().into(),
    }
}

/// Whether `c` belongs to a script whose letters join or reorder within a word (Arabic,
/// Syriac, Thaana, N'Ko, the Indic and Southeast Asian scripts, Tibetan, Mongolian and
/// their kin). Such a word is shaped as a whole or not at all.
pub(crate) fn joins(c: char) -> bool {
    matches!(c as u32,
        0x0600..=0x08ff
        | 0x0900..=0x0dff
        | 0x0e00..=0x0fff
        | 0x1000..=0x109f
        | 0x1700..=0x18af
        | 0x1900..=0x1aaf
        | 0x1b00..=0x1c4f
        | 0xa800..=0xa8ff
        | 0xa980..=0xaaff
        | 0xabc0..=0xabff
        | 0xfb50..=0xfdff
        | 0xfe70..=0xfeff
        | 0x10a00..=0x10a5f
        | 0x11000..=0x11dff)
}

/// A key cap: "Enter", "Ctrl K".
pub(crate) fn kbd<'a>(t: Tokens, keys: &'a str) -> El<'a> {
    container(mono(keys, t.cap_ink))
        .height(tk::KEY_CAP)
        .padding([0.0, tk::SPACE_XS])
        .center_y(tk::KEY_CAP)
        .style(styles::key_cap(t))
        .into()
}

/// How wide `kbd` draws `keys`.
pub(crate) fn kbd_width(keys: &str) -> f32 {
    keys.chars().count() as f32 * MONO_EM * tk::CAPTION + 2.0 * tk::SPACE_XS
}

/// A key hint beside what it does, where keys are what the person uses: none on a touch
/// screen. Add it with `Row::extend`, so that no gap is left for it.
pub(crate) fn key_hint<'a>(t: Tokens, keys: &'a str) -> Option<El<'a>> {
    (!crate::system::touch()).then(|| kbd(t, keys))
}

/// A quiet button on the window's chrome, tinted while `on`.
pub(crate) fn quiet<'a>(t: Tokens, content: impl Into<El<'a>>, on: bool, msg: Message) -> El<'a> {
    quiet_at(t, content, on, msg, tk::CONTROL)
}

/// A quiet button `height` tall (`bar::button`, for words that grow with the text size).
pub(crate) fn quiet_at<'a>(
    t: Tokens,
    content: impl Into<El<'a>>,
    on: bool,
    msg: Message,
    height: f32,
) -> El<'a> {
    button(mid(content))
        .height(height)
        .padding([0.0, tk::SPACE_MD])
        .on_press(msg)
        .flat_eased(t, tk::RADIUS_SM, on)
}

/// A picture alone to tap, in the middle of a finger's room: a page's back arrow.
pub(crate) fn icon_button<'a>(t: Tokens, picture: svg::Handle, msg: Message) -> El<'a> {
    icon_button_of(t, picture, tk::sizes().icon, msg)
}

/// As `icon_button`, the picture `size` large: a cross fills its square more than others do.
pub(crate) fn icon_button_of<'a>(
    t: Tokens,
    picture: svg::Handle,
    size: f32,
    msg: Message,
) -> El<'a> {
    let target = tk::sizes().target;
    button(mid(icon(picture, size)))
        .width(target)
        .height(target)
        .padding([0.0, (target - size) / 2.0])
        .on_press(msg)
        .flat_eased(t, target / 2.0, false)
}

/// The one filled button of a place: it starts work. `size` is its words' and `height` its
/// own.
pub(crate) fn primary<'a>(
    t: Tokens,
    words: impl text::IntoFragment<'a>,
    size: f32,
    height: f32,
    msg: Message,
) -> El<'a> {
    button(mid(label(words, size, t.on_spell).font(SANS_SEMIBOLD)))
        .height(height)
        .padding([0.0, tk::SPACE_MD])
        .on_press(msg)
        .primary_eased(t, tk::RADIUS_SM)
}

/// A secondary button: a soft fill with a hairline, for an action beside a primary one or
/// one that would read as text if it were `quiet`. The app's buttons come in three kinds:
/// `primary` (one per place), this, and `quiet`.
pub(crate) fn secondary<'a>(t: Tokens, content: impl Into<El<'a>>, msg: Message) -> El<'a> {
    secondary_at(t, content, msg, tk::CONTROL)
}

/// A secondary button `height` tall.
pub(crate) fn secondary_at<'a>(
    t: Tokens,
    content: impl Into<El<'a>>,
    msg: Message,
    height: f32,
) -> El<'a> {
    button(mid(content))
        .height(height)
        .padding([0.0, tk::SPACE_MD])
        .on_press(msg)
        .secondary_eased(t, tk::RADIUS_SM)
}

/// What a place with nothing in it says: a title, and under it why, or what to do.
pub(crate) fn said<'a>(
    t: Tokens,
    title: impl Into<String>,
    detail: impl Into<String>,
) -> iced::widget::Column<'a, Message> {
    let s = tk::sizes();
    column![
        label(title.into(), s.body, t.ink).font(SANS_SEMIBOLD),
        text(detail.into())
            .size(s.caption)
            .color(t.ink_muted)
            .font(sans()),
    ]
    .spacing(tk::SPACE_XS)
}

pub(crate) fn thin_scroll<'a>(t: Tokens, c: impl Into<El<'a>>) -> El<'a> {
    crate::touch::pan(thin_scrollable(t, c))
}

pub(crate) fn thin_scrollable<'a>(
    t: Tokens,
    c: impl Into<El<'a>>,
) -> iced::widget::Scrollable<'a, Message> {
    scrollable(c)
        .direction(scrollable::Direction::Vertical(
            thin_bar(styles::THUMB).spacing(0),
        ))
        .height(Length::Fill)
        .style(styles::scroll(t))
}

/// Whether the GPU renderer draws: then menus get a soft shadow. The software
/// renderer (tiny-skia, asked for with `ICED_BACKEND`) leaves a shadow's grey over content it
/// redraws only in part.
pub(crate) fn gpu() -> bool {
    // iced falls back to the software renderer by itself when no graphics adapter works
    // (Windows without a Direct3D 12 driver), so ask which one the window got; before it
    // has one, go by what was asked for.
    match crate::renderer::software() {
        Some(software) => !software,
        None => !std::env::var("ICED_BACKEND").is_ok_and(|b| b.contains("tiny-skia")),
    }
}

/// The raised box a menu sits in: a hairline and a soft shadow, or
/// on the software renderer a faint wider ring for depth.
pub(crate) fn raised<'a>(
    t: Tokens,
    content: impl Into<El<'a>>,
    radius: f32,
) -> container::Container<'a, Message> {
    let inner = container(content).style(styles::panel(t, radius));
    // The shadow is its own box under the menu: iced 0.14's software renderer paints a
    // container's shadow over that container's content, but not over a later layer.
    let shadow = container(Space::new().width(Length::Fill).height(Length::Fill))
        .style(styles::panel_shadow(t, radius));
    if gpu() {
        container(stack![inner].push_under(shadow)).padding(styles::RING)
    } else {
        container(inner)
            .padding(styles::RING)
            .style(styles::panel_ring(t, radius))
    }
}

/// How wide a tooltip may grow before its words wrap.
const TIP_W: f32 = 320.0;
/// How long the pointer rests on something before its tooltip shows.
const TIP_AFTER: std::time::Duration = std::time::Duration::from_millis(350);

/// A tooltip: `words` in a small raised box beside `over`, wrapped at `TIP_W` and kept inside
/// the window, once the pointer has rested a moment. Every tooltip in the window is one of
/// these. A touch screen has no pointer to rest, and a finger's last place would open one
/// over what it tapped: there `over` goes alone, and what a tooltip would say is on screen
/// some other way (the preview's name wraps instead of being cut).
pub(crate) fn tip<'a>(
    t: Tokens,
    over: impl Into<El<'a>>,
    words: impl Into<String>,
    at: tooltip::Position,
) -> El<'a> {
    if crate::system::touch() {
        return over.into();
    }
    // No colour and no box of its own: `tip::fading` draws both, fading in.
    let body = text(words.into())
        .size(tk::CAPTION)
        .font(sans())
        .wrapping(Wrapping::WordOrGlyph);
    let tooltip = tooltip(
        over,
        container(body).max_width(TIP_W).padding(crate::tip::PAD),
        at,
    )
    .gap(tk::SPACE_SM)
    .snap_within_viewport(true)
    .delay(TIP_AFTER);
    crate::tip::fading(t, gpu(), TIP_AFTER, tooltip)
}

/// `cell`, a text that is drawn cut where there is a `whole` of it, as that is to be read: its
/// tooltip then says it (`tip::whole`). Nothing on a touch screen, as with `tip`.
pub(crate) fn whole_over<'a>(
    t: Tokens,
    cell: impl Into<El<'a>>,
    whole: Option<Cow<'a, str>>,
) -> El<'a> {
    if crate::system::touch() {
        return cell.into();
    }
    crate::tip::whole(t, gpu(), TIP_AFTER, cell, whole)
}

/// `fit_text` of `s` as a label, whole in its tooltip where it is cut.
pub(crate) fn fit_label<'a>(t: Tokens, s: &str, room: f32, size: f32, ink: Color) -> El<'a> {
    let fitted = fit_text(s, room, size);
    let whole = (fitted != s).then(|| Cow::Owned(s.to_string()));
    whole_over(t, label(fitted, size, ink), whole)
}

/// "1 file", "2,345 files".
pub(crate) fn files(n: u64) -> String {
    counted(n, "file")
}

/// `s` with its first letter capitalized.
pub(crate) fn capitalized(s: &str) -> String {
    let mut rest = s.chars();
    let first = rest.next().into_iter().flat_map(char::to_uppercase);
    first.chain(rest).collect()
}

/// `s` with its first letter capitalized and a full stop at its end.
pub(crate) fn sentence(s: &str) -> String {
    let mut out = capitalized(s);
    if !out.is_empty() && !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// The box a preview's content scrolls in.
pub(crate) fn sunken<'a>(
    t: Tokens,
    content: impl Into<El<'a>>,
) -> container::Container<'a, Message> {
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true)
        .style(styles::sunken(t))
}

/// A scrollbar `width` wide, over what scrolls unless it is given `spacing`.
pub(crate) fn thin_bar(width: f32) -> scrollable::Scrollbar {
    scrollable::Scrollbar::new()
        .width(width)
        .scroller_width(width)
}

/// The side of a kind's colour in the disk space window's legends.
pub(crate) const SWATCH: f32 = 10.0;

pub(crate) fn swatch<'a>(c: Color) -> El<'a> {
    container(Space::new().width(SWATCH).height(SWATCH))
        .style(styles::bar(c, 2.0))
        .into()
}

/// IBM Plex Mono's advance, in ems.
pub(crate) const MONO_EM: f32 = 0.6;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_of_marks_emoji_and_control_pictures() {
        assert_eq!(sans_width("e\u{301}", 10.0), sans_width("e", 10.0));
        assert_eq!(sans_width("\u{5e9}\u{5b8}\u{5c1}", 10.0), 6.5);
        assert_eq!(sans_width("\u{1f468}\u{200d}\u{1f469}\u{fe0f}", 10.0), 25.0);
        assert_eq!(sans_width("\u{2705}\u{2b50}\u{23f0}", 10.0), 37.5);
        assert_eq!(sans_width("\u{240a}\u{2409}\u{fffd}", 10.0), 30.0);
    }

    #[test]
    fn wrapped_words_fit_their_lines_and_none_is_lost() {
        assert_eq!(wrap_text(" ", 100.0, 12.0), [""; 0]);
        assert_eq!(wrap_text("one line", 100.0, 12.0), ["one line"]);
        let path = "/home/ada/.config/dizzy-spell/a-folder-with-a-long-name/indexing.conf";
        let said = format!("It cannot be saved to {path}: the disk is full");
        let lines = wrap_text(&said, 100.0, 12.0);
        for (i, line) in lines.iter().enumerate() {
            assert!(sans_width(line, 12.0) <= 100.0, "{line}");
            // Nor does a line leave room for the word that starts the next one.
            let next = lines.get(i + 1).and_then(|l| l.split(' ').next());
            let longer = next.map(|word| format!("{line} {word}"));
            assert!(
                longer.is_none_or(|l| sans_width(&l, 12.0) > 100.0),
                "{line}"
            );
        }
        // The path starts where it stands, and goes on under it.
        assert!(lines[1].starts_with("saved to /home"), "{lines:?}");
        let all = |s: &str| s.replace(' ', "");
        assert_eq!(all(&lines.concat()), all(&said));
        // Room for nothing still ends.
        assert_eq!(wrap_text("ab c", 0.0, 12.0), ["a", "b", "c"]);
    }

    #[test]
    fn cut_words_fit_and_words_that_fit_are_whole() {
        let w = |s: &str| sans_width(s, 13.0);
        let path = "/data/Kunden/Projektunterlagen/2026/Photos";
        assert_eq!(cut_text(path, 1000.0, Cut::Start, w), path);
        for (cut, ends) in [
            (Cut::Start, "Photos"),
            (Cut::Middle, "tos"),
            (Cut::End, "…"),
        ] {
            let c = cut_text(path, 150.0, cut, w);
            assert!(
                w(&c) <= 150.0 && c.contains('…') && c.ends_with(ends),
                "{c}"
            );
        }
        assert_eq!(cut_text("ab", 0.0, Cut::End, w), "…");
    }
}
