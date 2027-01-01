//! What the disk space window shows.

use super::*;
use crate::tokens::{self as tk, Tokens};
use crate::treemap::Treemap;
use crate::view::{
    capitalized, cut_label, file_icon, files, fill, hfill, hline, icon, key_hint, label, mid,
    query_line, quiet, sans_width, swatch, thin_bar, thin_scrollable, tip, under_query, Cut,
    SWATCH,
};
use crate::{bar, group, icons, styles, MenuKind, SANS_SEMIBOLD};
use accesskit::Role;
use appcore::disk::Line;
use iced::widget::{button, column, container, mouse_area, row, scrollable, tooltip, Space};
use iced::{Alignment, Element, Length, Padding};

type El<'a> = Element<'a, Message>;

/// The room at the right for the totals by kind, and the window's width from which it shows.
pub(super) const SIDE: f32 = 272.0;
pub(super) const SIDE_FROM: f32 = tk::NARROW;
pub(super) const EDGE: f32 = tk::SPACE_XL;
/// The columns after the name.
const BAR_W: f32 = 84.0;
pub(super) const SIZE_W: f32 = 76.0;
const SHARE_W: f32 = 48.0;
const FILES_W: f32 = 88.0;
/// The words beside an entry that is set aside.
const ASIDE_W: f32 = 60.0;
const GAP: f32 = tk::SPACE_LG;
/// A list narrower than this leaves the bars out.
const BARS_FROM: f32 = 620.0;
/// The list says how many things each rule found from this width.
const COUNTS_FROM: f32 = 520.0;
/// Less room than this for why a rule lists something says nothing: it goes to a tooltip.
const WHY_LEAST: f32 = 96.0;
/// How far each opened folder's contents sit in.
const INDENT: f32 = 18.0;
/// The mark that opens a folder in place.
const OPENS: f32 = 16.0;
/// How high the line of the folders down to the one shown is.
const PLACE: f32 = tk::CONTROL + 2.0 * tk::SPACE_MD;
/// A breadcrumb's width at most.
const CRUMB_W: f32 = 200.0;

pub fn view<'a>(app: &'a App, w: &'a Window) -> El<'a> {
    let t = app.tokens;
    let side = app.width >= SIDE_FROM;
    let main_w = app.width - if side { SIDE + 1.0 } else { 0.0 } - 2.0 * EDGE;
    let body: El = match &w.page {
        // A search that cannot be weighed says why in place of an empty page.
        Some(page) if page.rows() > 0 || !w.lens_trouble() => {
            let main = column![
                headline(t, w, page, main_w),
                container(map(app, w, page)).height(Length::FillPortion(11)),
                caption(t, w, page, main_w),
                tabs(t, w),
            ]
            .push(
                container(match w.tray.review {
                    true => tray::list(t, &w.tray, main_w),
                    false if page.ask.tab == Tab::Tidy => {
                        column![w.tidy.head(t, page), list(t, w, page, main_w)].into()
                    }
                    false => list(t, w, page, main_w),
                })
                .height(Length::FillPortion(9)),
            );
            let main = container(main).padding([0.0, EDGE]).width(Length::Fill);
            if side {
                let line = fill(Space::new().width(1).height(Length::Fill), t.divider);
                row![main, line, side_panel(t, w, page)].into()
            } else {
                main.into()
            }
        }
        _ => nothing_yet(app, w),
    };
    fill(
        column![
            query_line(app),
            under_query(app),
            place(app, w),
            container(body).width(Length::Fill).height(Length::Fill),
        ]
        .push(tray::strip(t, &w.tray, app.width))
        .push(footer(app, w)),
        t.surface,
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn nothing_yet<'a>(app: &App, w: &Window) -> El<'a> {
    let t = app.tokens;
    let words = match &w.trouble {
        Some(No::Lens(why)) => why.clone(),
        Some(_) => "Sizes show here once the first index is complete.".into(),
        None => "Adding up sizes\u{2026}".into(),
    };
    container(label(words, tk::sizes().body, t.ink_muted))
        .center(Length::Fill)
        .into()
}

/// The folder shown, by the folders down to it, under the query line.
fn place<'a>(app: &'a App, w: &'a Window) -> El<'a> {
    let t = app.tokens;
    let s = tk::sizes();
    let above = disk::above(&w.ask.folder);
    let up_ink = if above.is_some() { t.ink } else { t.ink_faint };
    let up = button(mid(icon(icons::up(up_ink), s.icon)))
        .height(tk::CONTROL)
        .padding([0.0, tk::SPACE_SM])
        .on_press_maybe(above.is_some().then(|| say(Msg::Up)))
        .flat_eased(t, tk::RADIUS_SM, false);
    let up = crate::a11y::named(up, Role::Button, "Up a folder");
    let up = tip(t, up, "Up a folder (Backspace)", tooltip::Position::Bottom);

    let browse = (!w.ask.folder.as_os_str().is_empty()).then(|| {
        let words = label("Open folder", s.caption, t.ink_muted);
        quiet(t, words, false, say(Msg::Browse))
    });
    let pad = EDGE - tk::SPACE_SM;
    // What the button up, the one at the end and the gaps leave.
    let start = s.icon + 2.0 * tk::SPACE_SM + tk::SPACE_MD;
    let end = browse.as_ref().map_or(0.0, |_| {
        sans_width("Open folder", s.caption) + 3.0 * tk::SPACE_MD
    });
    let room = app.width - 2.0 * pad - start - end;
    let crumbs = container(crumbs(t, &w.ask.folder, room))
        .width(Length::Fill)
        .clip(true);

    container(
        row![up, crumbs]
            .extend(browse)
            .spacing(tk::SPACE_MD)
            .align_y(Alignment::Center),
    )
    .height(PLACE)
    .padding([0.0, pad])
    .align_y(Alignment::Center)
    .into()
}

/// The folders down to the one shown, each a way back to it, in `room` pixels. Where they do
/// not all fit, those in the middle go first, then the top; the one shown stays, cut if need be.
fn crumbs<'a>(t: Tokens, folder: &Path, room: f32) -> El<'a> {
    let size = tk::sizes().body;
    let at = tooltip::Position::Bottom;
    let all = disk::crumbs(folder);
    let last = all.len() - 1;
    let pad = 2.0 * tk::SPACE_MD;
    let gap_w = sans_width("\u{203a}", size);
    let wide = |name: &str| sans_width(name, size).min(CRUMB_W) + pad + gap_w;
    let own = sans_width(&all[last].0, size);
    let mark = wide("\u{2026}");
    let top_w = wide(&all[0].0);
    let beside = top_w + if last > 1 { mark } else { 0.0 };
    let top = last > 0 && room - pad - beside >= own.min(CRUMB_W / 2.0);
    // The mark for those left out, where there can be any.
    let marked = if last > usize::from(top) { mark } else { 0.0 };
    let kept = marked + if top { top_w } else { 0.0 };
    let mut left = room - pad - own.min(CRUMB_W) - kept;
    let mut from = last;
    while top && from > 1 && left >= wide(&all[from - 1].0) {
        from -= 1;
        left -= wide(&all[from].0);
    }

    let gap = || label("\u{203a}", size, t.ink_faint);
    let mut r = row![].align_y(Alignment::Center);
    for (i, (name, path)) in all[..last].iter().enumerate() {
        if i >= from || (i == 0 && top) {
            let name = cut_label(t, name, size, t.ink, false, CRUMB_W, Cut::Middle, at);
            r = r.push(quiet(t, name, false, say(Msg::Go(path.clone()))));
        } else if i + 1 == from {
            r = r
                .push(container(label("\u{2026}", size, t.ink_faint)).padding([0.0, tk::SPACE_MD]));
        } else {
            continue;
        }
        r = r.push(gap());
    }
    // Where one is: no button.
    let whole = &all[last].0;
    let name = crate::view::cut_text(whole, own.min(CRUMB_W) + left, Cut::Middle, |s| {
        sans_width(s, size)
    });
    let is_cut = name != *whole;
    let name = label(name, size, t.ink).font(SANS_SEMIBOLD);
    let name = container(name).padding([0.0, tk::SPACE_MD]);
    r.push(if is_cut {
        let name = crate::a11y::named(name, Role::Label, whole.clone());
        tip(t, name, whole.clone(), at)
    } else {
        name.into()
    })
    .into()
}

/// How large the folder is, or what the search found in it; while another is being added up,
/// how far that is.
fn headline<'a>(t: Tokens, w: &Window, page: &Page, room: f32) -> El<'a> {
    let s = tk::sizes();
    let big = s.query;
    let least = if page.at_least { "at least " } else { "" };
    let size = capitalized(&format!("{least}{}", data::size(page.bytes)));
    let lens = &page.ask.lens;
    let (words, ink) = match (&w.trouble, &w.loading) {
        (Some(No::Lens(why)), _) => (why.clone(), t.danger),
        (_, Some(l)) if !w.shows_place() && l.since.elapsed() > PATIENCE => (
            match l.stop.progress() {
                Some(p) => format!("Adding up\u{2026} {}%", p / 10),
                None => "Adding up\u{2026}".into(),
            },
            t.ink_muted,
        ),
        _ if lens.is_empty() => {
            let more = match (page.closed, page.at_least) {
                (true, _) => ". Only an administrator can look into this folder.",
                (_, true) => ". Some folders could not be read.",
                _ => "",
            };
            (format!("in {}{more}", files(page.files)), t.ink_muted)
        }
        _ => (
            format!(
                "in {} that match \u{201c}{}\u{201d}, {} of the {} here",
                files(page.files),
                data::shown(lens),
                disk::share(page.bytes, page.whole),
                data::size(page.whole)
            ),
            t.ink_muted,
        ),
    };
    let left = room - sans_width(&size, big) - tk::SPACE_LG;
    let words = cut_label(
        t,
        &words,
        s.body,
        ink,
        false,
        left,
        Cut::End,
        tooltip::Position::Bottom,
    );
    let size = label(size, big, t.ink).font(SANS_SEMIBOLD);
    row![]
        // The size of what a search before it found, which its reason must not seem to explain.
        .extend((!w.lens_trouble()).then(|| size.into()))
        .push(words)
        .spacing(tk::SPACE_LG)
        .height(tk::CONTROL + 2.0 * tk::SPACE_MD)
        .align_y(Alignment::Center)
        .into()
}

fn map<'a>(app: &'a App, w: &'a Window, page: &'a Page) -> El<'a> {
    let selected = page.selected.as_ref();
    let map = Treemap {
        t: app.tokens,
        scale: app.scale,
        map: page.picture.as_ref().map(|p| &p.map),
        names: &w.names,
        picture: w.picture.as_ref().map(|(_, h)| h),
        before: w.before.as_ref().map(|(_, h)| h),
        selected: selected.and_then(|s| s.tile),
        known: w.ask.area,
        on: |deed| say(Msg::Map(deed)),
    };
    let what = format!(
        "Treemap of {}. The list below has the same.",
        data::size(page.bytes)
    );
    crate::a11y::named(map, Role::Image, what)
}

/// What the box under the pointer is, or the selected one.
fn caption<'a>(t: Tokens, w: &Window, page: &Page, room: f32) -> El<'a> {
    let size = tk::sizes().caption;
    let map = page.picture.as_ref().map(|p| &p.map);
    let bytes = |tile: u32| map.and_then(|m| Some(m.tiles.get(tile as usize)?.size));
    let shown = match (&w.over, &page.selected) {
        (Some((tile, Some(entry))), _) => bytes(*tile).map(|b| (entry.as_ref(), b, 0)),
        (_, Some(s)) => {
            let line = s.line.and_then(|i| page.lines().get(i));
            let of_line = line.map(|l| (&s.item, l.size, l.online));
            of_line.or_else(|| Some((&s.item, bytes(s.tile?)?, 0)))
        }
        _ => None,
    };
    let line: El = match shown {
        Some((item, bytes, online)) => {
            let mut what = match (bytes, online) {
                (0, 1..) => String::new(),
                _ => format!(
                    "{}, {} of this folder",
                    data::size(bytes),
                    disk::share(bytes, page.bytes)
                ),
            };
            if online > 0 {
                let and = if what.is_empty() { "" } else { ", and " };
                what = format!("{what}{and}{} online only", data::size(online));
            }
            let left = room - sans_width(&what, size) - tk::SPACE_LG;
            let path = data::place_path(&item.row.path);
            let at = tooltip::Position::Top;
            row![
                cut_label(t, &path, size, t.ink, false, left, Cut::Path, at),
                label(what, size, t.ink_muted)
            ]
            .spacing(tk::SPACE_LG)
            .into()
        }
        None => label(
            "Click a box to find it in the list, double-click to go into its folder.",
            size,
            t.ink_faint,
        )
        .into(),
    };
    container(line)
        .height(tk::CONTROL + tk::SPACE_XS)
        .align_y(Alignment::Center)
        .clip(true)
        .into()
}

fn tabs<'a>(t: Tokens, w: &Window) -> El<'a> {
    let size = tk::sizes().body;
    let mut r = row![].spacing(tk::SPACE_XS).align_y(Alignment::Center);
    for tab in Tab::ALL {
        let on = tab == w.ask.tab && !w.tray.review;
        let words = label(tab.label(), size, if on { t.ink } else { t.ink_muted });
        let b = button(mid(words))
            .height(tk::CONTROL + tk::SPACE_XS)
            .padding([0.0, tk::SPACE_LG])
            .on_press(say(Msg::Tab(tab)))
            .style(styles::tab(t, tk::RADIUS_MD, on));
        r = r.push(b);
    }
    container(r).padding([tk::SPACE_XS, 0.0]).into()
}

/// The room the list's columns take after the name.
struct Columns {
    bar: bool,
    files: bool,
}

impl Columns {
    fn of(page: &Page, room: f32) -> Columns {
        Columns {
            bar: room >= BARS_FROM,
            files: match page.ask.tab {
                Tab::Contents => page.ask.lens.is_empty(),
                Tab::Largest => false,
                Tab::Types => true,
                // What a rule found also has its button to show.
                Tab::Tidy => room >= COUNTS_FROM,
            },
        }
    }

    fn width(&self) -> f32 {
        let part = |on: bool, w: f32| if on { w + GAP } else { 0.0 };
        SIZE_W + SHARE_W + 2.0 * GAP + part(self.bar, BAR_W) + part(self.files, FILES_W)
    }

    /// The columns after a name.
    fn row<'a>(
        &self,
        lead: El<'a>,
        bar: Option<El<'a>>,
        size: El<'a>,
        share: El<'a>,
        files: El<'a>,
    ) -> iced::widget::Row<'a, Message> {
        let end = |c: El<'a>, w: f32| container(c).width(w).align_x(Alignment::End);
        let bar = self
            .bar
            .then(|| container(bar.unwrap_or_else(|| Space::new().into())).width(BAR_W));
        row![container(lead).width(Length::Fill).clip(true)]
            .extend(bar.map(El::from))
            .push(end(size, SIZE_W))
            .push(end(share, SHARE_W))
            .extend(self.files.then(|| end(files, FILES_W).into()))
            .spacing(GAP)
            .align_y(Alignment::Center)
    }
}

fn list<'a>(t: Tokens, w: &'a Window, page: &'a Page, room: f32) -> El<'a> {
    let s = tk::sizes();
    let cols = Columns::of(page, room);
    let head = |words: &'static str| -> El { label(words, s.caption, t.ink_muted).into() };
    let first = match page.ask.tab {
        Tab::Types => "Type",
        _ => "Name",
    };
    let heads = cols.row(
        head(first),
        None,
        head("Size"),
        head("Share"),
        head(if page.ask.tab == Tab::Tidy {
            "Items"
        } else {
            "Files"
        }),
    );
    let heads = container(heads)
        .height(tk::CONTROL)
        .padding(Padding::from([0.0, tk::ROW_PAD]).right(tk::ROW_PAD + styles::THUMB))
        .align_y(Alignment::Center);

    let n = page.rows();
    if n == 0 {
        let words = match page.ask.lens.is_empty() {
            _ if page.ask.tab == Tab::Tidy => w.tidy.nothing(page),
            true => "Nothing in this folder takes up space.",
            false => "Nothing here matches.",
        };
        let words = label(words, s.body, t.ink_muted);
        return column![
            heads,
            hline(t.divider, 1.0),
            container(words).padding([tk::SPACE_LG, tk::ROW_PAD])
        ]
        .into();
    }
    let inner = room - 2.0 * tk::ROW_PAD - styles::THUMB;
    let line = move |i| match page.ask.tab {
        Tab::Types => type_row(t, page, i, &cols, inner),
        _ => entry_row(t, w, page, i, &cols, inner),
    };
    let shown = crate::tall::rows(s.row.to_bits().into(), n, 0.0, move |_| s.row, line);
    // The scrollbar has a lane of its own, whether it shows or not: the rows keep their width, and
    // their figures stay under the titles.
    let shown = container(shown).padding(Padding::ZERO.right(styles::THUMB));
    let list = thin_scrollable(t, shown)
        .direction(scrollable::Direction::Vertical(thin_bar(styles::THUMB)))
        .id(Id::new(LIST))
        .width(Length::Fill)
        // The rows come in view by themselves: only what is not read yet is asked for.
        .on_scroll(|v| match w.scrolled(v.absolute_offset().y) {
            true => say(Msg::Scrolled),
            false => Message::Noop,
        });
    let list = crate::quiet::quiet(list, |m| !matches!(m, Message::Noop));
    let list = crate::quiet::height_check(list, w.height, |size| say(Msg::Height(size)));
    column![heads, hline(t.divider, 1.0), list].into()
}

/// A bar filled as far as `part` is of `whole`.
fn share_bar<'a>(t: Tokens, part: u64, whole: u64) -> El<'a> {
    const H: f32 = 6.0;
    let p = if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64) as f32
    };
    let on = (BAR_W * p).round().max(if part > 0 { 2.0 } else { 0.0 });
    let done =
        container(Space::new().width(on).height(H)).style(styles::bar(t.spell_fill, H / 2.0));
    container(done)
        .width(BAR_W)
        .style(styles::bar(t.surface_sunken, H / 2.0))
        .into()
}

/// The size of a line, "Online" for what only its cloud service has.
pub(super) fn least(l: &Line) -> String {
    if l.size == 0 && l.online > 0 {
        return "Online".into();
    }
    let least = if l.at_least { "\u{2265} " } else { "" };
    format!("{least}{}", data::size(l.size))
}

fn entry_row<'a>(
    t: Tokens,
    w: &Window,
    page: &'a Page,
    i: usize,
    cols: &Columns,
    room: f32,
) -> El<'a> {
    let s = tk::sizes();
    let l = &page.lines()[i];
    // Not read yet: room for it, which fills in when it comes.
    let Some(item) = page.entry(i) else {
        return Space::new().height(s.row).into();
    };
    if let Entry::Rule(rule) = l.item {
        return rule_row(t, l, rule, cols, room);
    }
    let selected = page.selected.as_ref().is_some_and(|x| x.line == Some(i));
    let copy = page.copy_of(&item.row.path).filter(|_| l.depth > 0);
    let tidy = page.ask.tab == Tab::Tidy;
    let tree = page.ask.tab == Tab::Contents;
    let indent = f32::from(l.depth.min(24)) * INDENT;
    let lead = match (tree, tidy) {
        (true, _) => indent + OPENS + tk::SPACE_XS,
        (_, true) => OPENS + tk::SPACE_MD,
        _ => 0.0,
    };
    let aside = w.tray.holds(&item.row.path).is_some();
    let mark = if aside { ASIDE_W + tk::SPACE_MD } else { 0.0 };
    let left = (room - cols.width() - lead - s.icon - GAP - mark).max(0.0);
    let at = tooltip::Position::Top;
    let ink = if aside { t.ink_faint } else { t.ink };
    let name_w = sans_width(&item.name, s.body);
    let mut name = row![].align_y(Alignment::Center).spacing(tk::SPACE_MD);
    if tree {
        let opens: El = match l.folder {
            Some(_) => {
                let mark = match l.open {
                    true => icons::chevron(t.ink_muted),
                    false => icons::chevron_right(t.ink_muted),
                };
                let b = button(container(icon(mark, 10.0)).center(OPENS))
                    .padding(0)
                    .on_press(say(Msg::Toggle(i)))
                    .flat_eased(t, tk::RADIUS_SM, false);
                let what = if l.open { "Close" } else { "Open" };
                crate::a11y::named(b, Role::Button, format!("{what} {}", item.name))
            }
            None => Space::new().width(OPENS).into(),
        };
        name = name.push(row![Space::new().width(indent), opens]);
    } else if tidy {
        name = name.push(Space::new().width(OPENS));
    }
    name = name.push(file_icon(t, &item.row.path, item.row.is_dir, &item.row.ext));
    let cut = Cut::Middle;
    if tree {
        name = name.push(cut_label(t, &item.name, s.body, ink, false, left, cut, at));
    } else {
        // Where it is, in the room its name leaves.
        let own = name_w.min(left * 0.6);
        let rest = left - own - tk::SPACE_LG;
        let folder = if selected { t.ink_muted } else { t.ink_faint };
        name = name.push(cut_label(t, &item.name, s.body, ink, false, own, cut, at));
        let (place, cut) = match copy {
            Some(c) => {
                let other = data::place_path(&c.other);
                (format!("{}, same as {other}", item.folder), Cut::Middle)
            }
            None => (item.folder.clone(), Cut::Path),
        };
        name = name.push(cut_label(
            t, &place, s.caption, folder, false, rest, cut, at,
        ));
    }
    if aside {
        name = name.push(container(label("set aside", s.caption, t.ink_muted)).width(ASIDE_W));
    }
    let files = l.files.map(group).unwrap_or_default();
    let number = |words: String| -> El { label(words, s.caption, t.ink_muted).into() };
    let content = cols.row(
        name.into(),
        Some(share_bar(t, l.size, l.of)),
        label(least(l), s.caption, t.ink).into(),
        number(disk::share(l.size, l.of)),
        number(files),
    );
    let b = button(mid(content))
        .height(s.row)
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press(say(Msg::Row(i)))
        .flat_row(t, tk::RADIUS_MD, selected);
    mouse_area(b).on_right_press(say(Msg::RowMenu(i))).into()
}

/// What a rule found, as one line that opens to all of it. As the window narrows it leaves
/// out why it is listed, then the bar, then how sure it is; the button always shows. Every
/// rule's line leaves out the same, or their columns would not line up.
fn rule_row<'a>(t: Tokens, l: &Line, rule: Rule, cols: &Columns, room: f32) -> El<'a> {
    let s = tk::sizes();
    let mark = match l.open {
        true => icons::chevron(t.ink_muted),
        false => icons::chevron_right(t.ink_muted),
    };
    let name = rule.name();
    let sure = tidy::sure(rule);
    let widest = |of: fn(Rule) -> &'static str, size: f32| {
        let widths = Rule::ALL.iter().map(|&r| sans_width(of(r), size));
        widths.fold(0.0, f32::max)
    };
    let sure_w = widest(tidy::sure, s.caption) + 2.0 * tk::SPACE_SM + tk::SPACE_MD;
    let words = "Set all aside";
    let button_w = sans_width(words, s.caption) + 2.0 * tk::SPACE_MD + 2.0;
    let left = room - cols.width() - OPENS - button_w - 3.0 * tk::SPACE_MD;
    let name_w = widest(Rule::name, s.body);
    let mut spare = left - name_w;
    let bar = cols.bar && spare >= sure_w;
    if cols.bar && !bar {
        spare += BAR_W + GAP;
    }
    let pill = (spare >= sure_w).then(|| {
        container(label(sure, s.caption, t.ink_muted))
            .padding([tk::SPACE_XXS, tk::SPACE_SM])
            .style(styles::bar(t.surface_sunken, tk::RADIUS_SM))
            .into()
    });
    let why_w = spare - sure_w - tk::SPACE_MD + name_w - sans_width(name, s.body);
    let aside = quiet(
        t,
        label(words, s.caption, t.ink_muted),
        false,
        tidy::say(tidy::Msg::Aside(rule)),
    );
    let at = tooltip::Position::Top;
    let said = why_w >= WHY_LEAST;
    let mut named = label(name, s.body, t.ink).into();
    if !said {
        named = tip(t, named, rule.why(), at);
    }
    let why = said.then(|| {
        let (why, ink) = (rule.why(), t.ink_faint);
        cut_label(t, why, s.caption, ink, false, why_w, Cut::End, at)
    });
    let lead = row![
        container(icon(mark, 10.0)).center(OPENS),
        container(named).max_width(left).clip(true)
    ]
    .extend(pill)
    .extend(why)
    .push(hfill())
    .push(crate::a11y::named(
        aside,
        Role::Button,
        format!("Set all aside: {name}"),
    ))
    .align_y(Alignment::Center)
    .spacing(tk::SPACE_MD);
    let number = |words: String| -> El { label(words, s.caption, t.ink_muted).into() };
    let n = l.files.unwrap_or_default();
    let content = Columns { bar, ..*cols }.row(
        lead.into(),
        Some(share_bar(t, l.size, l.of)),
        label(least(l), s.caption, t.ink).into(),
        number(disk::share(l.size, l.of)),
        number(crate::counted(n, "item")),
    );
    let b = button(mid(content))
        .height(s.row)
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press(tidy::say(tidy::Msg::Toggle(rule)))
        .flat_row(t, tk::RADIUS_MD, false);
    let what = if l.open { "Close" } else { "Open" };
    crate::a11y::named(b, Role::Button, format!("{what} {name}"))
}

fn type_row<'a>(t: Tokens, page: &'a Page, i: usize, cols: &Columns, room: f32) -> El<'a> {
    let s = tk::sizes();
    let e = &page.types[i];
    let left = (room - cols.width() - SWATCH - GAP).max(0.0);
    let (ext, press) = match e.ext.as_str() {
        "" => ("No extension".to_string(), None),
        ext => (format!(".{ext}"), Some(say(Msg::Ext(ext.into())))),
    };
    let own = sans_width(&ext, s.body).min(left * 0.6);
    let at = tooltip::Position::Top;
    let number = |words: String| -> El { label(words, s.caption, t.ink_muted).into() };
    let name = row![
        kind_swatch(t, e.kind),
        cut_label(t, &ext, s.body, t.ink, false, own, Cut::End, at),
        label(disk::kind_name(e.kind), s.caption, t.ink_faint)
    ]
    .spacing(tk::SPACE_MD)
    .align_y(Alignment::Center);
    let content = cols.row(
        name.into(),
        Some(share_bar(t, e.bytes, page.bytes)),
        label(data::size(e.bytes), s.caption, t.ink).into(),
        number(disk::share(e.bytes, page.bytes)),
        number(group(e.files)),
    );
    button(mid(content))
        .height(s.row)
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press_maybe(press)
        .flat_row(t, tk::RADIUS_MD, false)
}

fn kind_swatch<'a>(t: Tokens, kind: engine::SpaceKind) -> El<'a> {
    swatch(t.kinds[disk::kind_index(kind)])
}

/// What is at the right of the map and the list.
fn side_panel<'a>(t: Tokens, w: &'a Window, page: &'a Page) -> El<'a> {
    let room = SIDE - 2.0 * EDGE;
    let parts = column![kinds(t, page, room)]
        .extend(tidy::panel(t, page))
        .extend(w.drives.view(t, page, room))
        .spacing(tk::SPACE_XL);
    container(thin_scrollable(t, container(parts).padding([0.0, EDGE])))
        .width(SIDE)
        .height(Length::Fill)
        .padding([tk::SPACE_MD, 0.0])
        .into()
}

/// The folder's files by kind: also what the treemap's colours mean.
fn kinds<'a>(t: Tokens, page: &'a Page, room: f32) -> El<'a> {
    let s = tk::sizes();
    let total: u64 = page.kinds.iter().map(|k| k.bytes).sum();
    let mut strip = row![].spacing(1.0);
    let mut legend = column![].spacing(tk::SPACE_SM);
    let gaps = page.kinds.len().saturating_sub(1) as f32;
    for k in page.kinds.iter() {
        if total > 0 && k.bytes > 0 {
            let w = (k.bytes as f64 / total as f64) as f32 * (room - gaps);
            let part = Space::new().width(w.max(1.0)).height(12);
            strip = strip.push(fill(part, t.kinds[disk::kind_index(k.kind)]));
        }
        let what = row![
            kind_swatch(t, k.kind),
            label(disk::kind_name(k.kind), s.caption, t.ink),
            hfill(),
            label(data::size(k.bytes), s.caption, t.ink_muted)
        ]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center);
        // Of what was measured, only the bytes are known by kind.
        legend = legend.push(match k.files {
            0 => what.into(),
            n => tip(t, what, files(n), tooltip::Position::Left),
        });
    }
    let title = match page.ask.lens.is_empty() {
        true => "By type, this folder",
        false => "By type, what matches",
    };
    column![
        container(label(title, s.caption, t.ink_muted).font(SANS_SEMIBOLD))
            .height(tk::CONTROL)
            .align_y(Alignment::Center),
        container(strip).width(room).clip(true),
        legend,
    ]
    .extend(online(t, page))
    .spacing(tk::SPACE_LG)
    .into()
}

/// How much of the folder is in none of the sizes, if any: its files that are online only.
pub(super) fn online<'a>(t: Tokens, page: &Page) -> Option<El<'a>> {
    let s = tk::sizes();
    let what = row![
        label("Online only", s.caption, t.ink),
        hfill(),
        label(data::size(page.online), s.caption, t.ink_muted)
    ];
    let why = "Files that OneDrive or another cloud service keeps online. They take up no space \
               here, so no size counts them. A folder never opened here may hold more.";
    (page.online > 0).then(|| tip(t, what, why, tooltip::Position::Left))
}

fn footer<'a>(app: &'a App, w: &'a Window) -> El<'a> {
    let t = app.tokens;
    let c = bar::text();
    let note = app
        .notice
        .as_ref()
        .map(|n| bar::cut_note(t, data::shown(n).into_owned(), t.ink));
    let mut end = Vec::new();
    if let Some(item) = w.selected_item().filter(|_| !w.tray.has_enter()) {
        let words = match item.row.is_dir {
            true => "Go into folder",
            false => "Open",
        };
        end.push(bar::button(
            t,
            row![label(words, c, t.ink).font(SANS_SEMIBOLD)]
                .extend(key_hint(t, "Enter"))
                .spacing(tk::SPACE_SM)
                .align_y(Alignment::Center),
            false,
            Message::Key(Press::Enter),
        ));
        end.push(bar::rule(app));
    }
    let open = app
        .menu
        .as_ref()
        .is_some_and(|m| m.kind == MenuKind::Actions && m.anchor.is_none());
    end.push(bar::settings(app, !app.narrow()));
    end.push(bar::button(
        t,
        row![label("Actions", c, t.ink)]
            .extend(key_hint(t, "Ctrl K"))
            .spacing(tk::SPACE_SM)
            .align_y(Alignment::Center),
        open,
        Message::OpenMenu(MenuKind::Actions),
    ));
    bar::bar(
        app,
        vec![bar::status(app)],
        note,
        end,
        app.width >= bar::USE_FROM,
    )
}
