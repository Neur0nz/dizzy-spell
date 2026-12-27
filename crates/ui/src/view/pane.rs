//! The preview pane: beside the list, over it, or the whole page of a phone.

use super::find_line::{find_button, find_line};
use super::rows::DOT;
use super::*;
use crate::Action;
use iced::widget::column;

pub(crate) fn pane<'a>(app: &'a App) -> El<'a> {
    let t = app.tokens;
    let Some(r) = app.pane_item() else {
        // Nothing to show: the pane keeps its place (see `view`), with a word on what would
        // fill it where a line is selected that has no preview. With no results at all the
        // list says why, and one voice is enough.
        let words = match app.list.is_empty() {
            _ if app.on_offer() => "This line looks for your words inside files",
            _ if app.list.is_blank() || app.entry_to_come() => "",
            true => "",
            false => "Select a file to see it here",
        };
        let words = label(words, tk::sizes().caption, t.ink_faint).wrapping(Wrapping::WordOrGlyph);
        return fill(
            container(words)
                .center(Length::Fill)
                .padding([0.0, PANE_PAD]),
            t.surface_raised,
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .into();
    };
    let inner = pane_inner(app);

    let touch = crate::system::touch();
    let s = tk::sizes();
    let page = touch && app.paged();
    // A phone keeps the height for the preview: the type, size and time share a line.
    let phone = app.phone();
    // Beside the soft keyboard on a phone on its side there is room for the name and the buttons.
    let short = app.short();
    let tap = if short { s.control } else { s.target };
    let kind = match r.type_label.as_str() {
        _ if r.row.is_dir => "Folder",
        "" => "File",
        label => label,
    };
    let modified = data::full_time(r.row.modified);
    let sub = if phone {
        let parts = [kind, r.size.as_str(), modified.as_str()];
        let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        parts.join(DOT)
    } else {
        kind.to_string()
    };
    // What a file with text in it can be looked through with stands beside the name.
    let finds = app.can_find();
    let find_room = if finds { HIDE } else { 0.0 };
    // On a touch screen the whole name wraps, as there is no tooltip to show it whole.
    let wraps = touch && !short;
    let name = if wraps {
        r.name.clone()
    } else {
        fit_text(&r.name, inner - 48.0 - find_room, s.heading)
    };
    let cut = name != r.name;
    let name = data::name_shown(&name).into_owned();
    // Clipped where the estimate is short, so it never runs under the hide button.
    let heading: El = container(
        text(name)
            .size(s.heading)
            .font(SANS_SEMIBOLD)
            .color(t.ink)
            .wrapping(if wraps {
                Wrapping::WordOrGlyph
            } else {
                Wrapping::None
            }),
    )
    .width(Length::Fill)
    .clip(true)
    .into();
    // A cut name is whole in its tooltip.
    let heading = if cut {
        tip(
            t,
            heading,
            data::name_shown(&r.name).into_owned(),
            tooltip::Position::Bottom,
        )
    } else {
        heading
    };
    let sub = label(sub, s.caption, t.ink_muted).wrapping(Wrapping::WordOrGlyph);
    let title = column![heading]
        .push((!short).then_some(sub))
        .spacing(tk::SPACE_XXS)
        .width(Length::Fill);
    let head = if page {
        // The way back stands at a page's top left, as over Settings, and level with the name's
        // first line where that takes several.
        let back = icon_button(t, icons::back(t.ink), Message::TogglePreview);
        let back = container(back).height(tap).align_y(Alignment::Center);
        let back = crate::a11y::named(back, Role::Button, "Back to results");
        let under = if short {
            0.0
        } else {
            tk::SPACE_XXS + tk::line(s.caption)
        };
        let level = ((tap - tk::line(s.heading) - under) / 2.0).max(0.0);
        // Its arrow, not the room around it, is in line with what stands under it.
        let out = (s.target - s.icon) / 2.0;
        let find = finds.then(|| find_button(t, tap, s.icon));
        let title = container(title).padding(Padding::ZERO.top(level));
        let row = row![back, title].push(find).spacing(tk::SPACE_XS);
        // So is the glass, at the other side.
        let right = if finds { -out } else { 0.0 };
        container(row).padding(Padding::ZERO.left(-out).right(right))
    } else {
        let (hide_box, mark) = if touch {
            (tap, tk::ICON)
        } else {
            (HIDE, HIDE_MARK)
        };
        let hide = button(mid(icon(icons::cross(t.ink_muted), mark)))
            .width(hide_box)
            .height(hide_box)
            .padding([0.0, (hide_box - mark) / 2.0])
            .on_press(Message::TogglePreview)
            .flat_eased(t, tk::RADIUS_MD, false);
        let hide = crate::a11y::named(hide, Role::Button, "Hide preview");
        let hide = tip(t, hide, "Hide preview  Ctrl I", tooltip::Position::Left);
        let find = finds.then(|| find_button(t, hide_box, if touch { mark } else { FIND_MARK }));
        let buttons = row![].push(find).push(hide);
        container(
            row![title, buttons]
                .spacing(tk::SPACE_MD)
                .align_y(Alignment::Center),
        )
    };

    let gap = match phone {
        _ if short => tk::SPACE_XXS,
        true => tk::SPACE_SM,
        false => tk::SPACE_LG,
    };

    // The folders above it; each searches inside itself.
    // On a touch screen there is room for a finger around each.
    let crumb_pad = if touch {
        [tk::SPACE_MD, tk::SPACE_XS]
    } else {
        [0.0, 0.0]
    };
    let crumb = |words: String, folder: std::path::PathBuf| {
        button(label(words, s.caption, t.ink_faint))
            .padding(crumb_pad)
            .on_press(Message::SearchIn(folder))
            .style(styles::link(t))
    };
    // Under home the crumbs start at Home, as the rows show the folder (`data::place_path`).
    let home = oskit::dirs::home().filter(|h| h.parent().is_some());
    let mut folders: Vec<(String, std::path::PathBuf)> = Vec::new();
    let (mut acc, rest) = match home.as_deref().map(|h| (h, r.row.folder.strip_prefix(h))) {
        Some((h, Ok(rest))) => {
            folders.push(("Home".into(), h.to_path_buf()));
            (h.to_path_buf(), rest.to_path_buf())
        }
        _ => (std::path::PathBuf::new(), r.row.folder.clone()),
    };
    for comp in rest.components() {
        acc.push(comp);
        let shown = match comp {
            std::path::Component::RootDir if !folders.is_empty() => continue,
            std::path::Component::RootDir => "/".to_string(),
            c => data::shown(&c.as_os_str().to_string_lossy()).into_owned(),
        };
        folders.push((shown, acc.clone()));
    }
    // A touch screen wraps them, as it has no tooltip to show them all. Elsewhere they keep to
    // one line, so that what is under them stays in place from entry to entry.
    if !touch {
        folders = one_line(folders, inner, s.caption);
    }
    let mut crumbs = iced::widget::Row::new()
        .spacing(tk::SPACE_XS - crumb_pad[1])
        .align_y(Alignment::Center);
    for (i, (name, folder)) in folders.into_iter().enumerate() {
        if i > 0 {
            crumbs = crumbs.push(label("›", s.caption, t.ink_faint));
        }
        // A folder wider than the pane keeps its start and end.
        let name = fit_text(&name, inner - 2.0 * crumb_pad[1], s.caption);
        crumbs = crumbs.push(crumb(name, folder));
    }
    let crumbs: El = match touch {
        true => crumbs.wrap().into(),
        false => container(crumbs)
            .height(tk::line(s.caption))
            .clip(true)
            .into(),
    };
    // Their words, not the room around them, are in line with the rest.
    let crumbs = container(crumbs).padding(Padding::ZERO.horizontal(-crumb_pad[1]));
    // The whole path, which the crumbs from Home and the rows leave out, over the hint.
    let mut about = column![tip(
        t,
        crumbs,
        format!(
            "{}\nClick a folder to search inside it",
            data::shown(&r.row.folder.display().to_string())
        ),
        tooltip::Position::Bottom,
    )]
    .spacing(gap);

    // Facts under it.
    let fact = |k: &'static str, v: String| -> El<'static> {
        row![
            container(label(k, s.caption, t.ink_muted))
                .width((FACT_KEY * s.caption / tk::MEASURED_AT).ceil()),
            text(v).size(s.caption).color(t.ink).font(sans())
        ]
        .align_y(Alignment::Start)
        .into()
    };
    let mut facts = Vec::new();
    if !phone && !r.page {
        facts.push(fact("Modified", modified));
        // A folder's is the total beneath it, where the index counts that.
        if !r.size.is_empty() {
            // The exact count only where the short form rounds.
            let size = if r.row.size < 1024 {
                r.size.clone()
            } else {
                format!("{} ({} bytes)", r.size, group(r.row.size))
            };
            facts.push(fact("Size", size));
        }
    }
    // The optional attributes, where the index keeps them.
    facts.extend(
        data::attr_facts(&r.row)
            .into_iter()
            .map(|(k, v)| fact(k, v)),
    );
    // What a page of the settings is for, or where it is among them: it has no folder.
    if r.page {
        let what = label(r.folder.clone(), s.caption, t.ink_muted);
        about = column![what.wrapping(Wrapping::WordOrGlyph)];
    }
    if !facts.is_empty() {
        about = about.push(column(facts).spacing(tk::SPACE_XXS));
    }
    let about = (!short).then(|| about.into());
    // The find line over the content, in the same place of the tree whatever is under it, so that
    // it keeps its focus from file to file.
    let line = app.find_line().map(|f| find_line(app, f));
    let finding = line.is_some();
    let line = line.map(|l| container(l).padding(Padding::ZERO.top(gap)).into());
    let head = column![head, or_empty(about)].spacing(gap);
    let content = column![column![head, or_empty(line)]].spacing(gap);

    // The file's content takes the room left under the facts, and scrolls on its own.
    // This entry's preview, once read, if it has something to show.
    let read = app.shown.as_ref().filter(|p| p.ask.path == r.row.path);
    let shown = read.filter(|p| !matches!(p.body, Body::None | Body::Note(_)));
    // What can be done with it: a file with nothing to show, and every folder. On a tablet every
    // file, as it has no key for them and nothing else says so; on a phone the bottom bar has them
    // (`App::entry_bar`), but in a short window, which has no bar.
    let in_bar = app.entry_bar();
    let actions = || {
        let height = (tk::CONTROL + 4.0).max(tap);
        let other = |(words, msg): (&'static str, Message)| {
            button(mid(label(words, s.caption, t.ink)))
                .height(height)
                .padding([0.0, tk::SPACE_LG])
                .on_press(msg)
                .secondary_eased(t, tk::RADIUS_SM)
        };
        let words = label(open_word(app, r), s.caption, t.on_spell).font(SANS_SEMIBOLD);
        let open = button(mid(words))
            .height(height)
            .padding([0.0, tk::SPACE_LG])
            .on_press(Message::Open)
            .primary_eased(t, tk::RADIUS_SM);
        let share = (touch && shares(r)).then(|| other(SHARE));
        // Its files are looked through by the search, whose list has room for what is found.
        let inside = (r.row.is_dir && app.engine.reads_files())
            .then(|| (SEARCH_FILES, Message::SearchFilesIn(r.row.path.clone())));
        (!in_bar).then(|| {
            row![open]
                .push(share)
                .push((!r.page).then(|| other(SHOW_IN_FOLDER)))
                .push(inside.map(other))
                .spacing(tk::SPACE_SM)
                .align_y(Alignment::Center)
                .wrap()
                .into()
        })
    };
    // The actions and the preview are one child, with a place for the actions whether they are
    // there or not: they come and go with the soft keyboard, and the preview's scroll position is
    // kept by its place.
    let over = |shown: El<'a>| {
        // A folder has its actions at once, and what it holds under them once read.
        let actions: Option<El> = (r.row.is_dir || touch).then(actions).flatten();
        let actions = actions.map(|a| container(a).padding(Padding::ZERO.bottom(gap)).into());
        column![or_empty(actions), shown].height(Length::Fill)
    };
    // Still being read (an app never is, and has its actions at once): the box what comes will
    // stand in, so that it does not go and come back while arrowing through slow files.
    let waits = app.pane_waits();
    let boxed = waits && (r.row.is_dir || finding || crate::preview::Kind::of(&r.row.path).boxed());
    let content = match shown {
        Some(p) => content
            .push(over(preview_box(t, p, &app.markdown, inner, app.marks(p))))
            .height(Length::Fill),
        None if boxed => content
            .push(over(sunken(t, Space::new()).into()))
            .height(Length::Fill),
        None if waits => content,
        None if r.row.is_dir => content.push(actions()),
        None if short => content.push(actions()),
        // Nothing to preview: its type's icon, large, why if there is something to say, and
        // what can be done with it, rather than a blank.
        None => {
            let why = read.and_then(|p| match &p.body {
                Body::Note(why) => Some(
                    label(why.as_str(), s.caption, t.ink_muted).wrapping(Wrapping::WordOrGlyph),
                ),
                _ => None,
            });
            if page {
                let shown = column![big_icon(t, r)].push(why);
                let shown = container(shown.align_x(Alignment::Center));
                let room = tk::SPACE_XXL;
                let shown = shown.center_x(Length::Fill).padding([room, 0.0]);
                content.push(shown).push(actions())
            } else {
                content.push(big_icon(t, r)).push(why).push(actions())
            }
        }
    };
    // The button beside the name brings its own room.
    let (top, bottom) = match phone {
        _ if short => (0.0, 0.0),
        true => (tk::SPACE_XS, tk::SPACE_LG),
        false => (tk::SPACE_LG, tk::SPACE_LG),
    };
    let content = container(content).padding(Padding {
        top,
        bottom,
        ..Padding::from([0.0, PANE_PAD])
    });
    let content: El = if shown.is_some() || boxed {
        content.height(Length::Fill).into()
    } else {
        thin_scroll(t, content)
    };
    fill(content, t.surface_raised)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// What opening `item` is called.
pub(crate) fn open_word(app: &App, item: &Item) -> &'static str {
    match (item.row.is_dir, &app.pick) {
        (true, _) => "Open folder",
        (false, Some(_)) => "Choose",
        (false, None) => "Open",
    }
}

/// Whether the system can share `item`.
pub(crate) fn shares(item: &Item) -> bool {
    crate::system::deeds().share && !item.row.is_dir
}

pub(crate) const SHARE: (&str, Message) = ("Share", Message::Act(Action::Share));
pub(crate) const SHOW_IN_FOLDER: (&str, Message) = ("Show in folder", Message::Reveal);
/// On a folder: a search for words in the files under it.
const SEARCH_FILES: &str = "Search inside its files";

/// The pane's padding at the left and right.
const PANE_PAD: f32 = tk::SPACE_XL;
/// The hide button at the pane's top right, and its cross.
const HIDE: f32 = 28.0;
const HIDE_MARK: f32 = 10.0;
/// The glass of the find button before it.
const FIND_MARK: f32 = 16.0;
/// The width of a fact's key ("Modified") in the pane.
const FACT_KEY: f32 = 64.0;
/// In a narrow window, the floating pane leaves this much of the list showing.
const FLOAT_MARGIN: f32 = 48.0;
/// A window narrower than the pane and this much of the list, a phone's, gives the pane its
/// whole width: a strip of cut names beside it would only be in the way (`App::paged`). Its
/// close button, Esc, Android's Back and a new search go back to the list.
pub(crate) const FLOAT_LIST_MIN: f32 = 240.0;

/// The floating pane's width in a narrow window.
pub(crate) fn float_width(app: &App) -> f32 {
    if app.paged() {
        app.width
    } else {
        tk::PANE.min(app.width - FLOAT_MARGIN).max(0.0)
    }
}
/// The line between the list and the pane catches the pointer this wide.
const EDGE_GRAB: f32 = 5.0;

/// The pane's width less its padding.
fn pane_inner(app: &App) -> f32 {
    let w = if app.paged() {
        float_width(app)
    } else if app.narrow() {
        // Less the line at its left.
        float_width(app) - 1.0
    } else {
        app.pane_width()
    };
    w - 2.0 * PANE_PAD
}

/// The line between the results and the pane: drag it to make the pane wider or narrower.
pub(crate) fn pane_edge(app: &App) -> El<'_> {
    let t = app.tokens;
    let held = app.pane_drag.is_some();
    let line = if held { t.spell } else { t.divider };
    let edge = mouse_area(
        container(
            container(Space::new())
                .width(1)
                .height(Length::Fill)
                .style(styles::solid(line)),
        )
        .width(EDGE_GRAB)
        .height(Length::Fill)
        .align_x(Alignment::Center),
    )
    .interaction(Interaction::ResizingHorizontally);
    // The edge ends the drag it starts, wherever the button comes up, even when the press
    // and the release reach the app together (see `pressed_at`).
    crate::pressed_at::pressed_at(edge, |_| Message::PaneGrab)
        .on_drag(|by| Message::PaneDrag(by.x))
        .on_release(Message::BarRelease)
        .held(held.then_some(Interaction::ResizingHorizontally))
        .into()
}

/// `folders`, from the top one down, with those left out that have no room in one line of `room`
/// pixels: the ones in the middle first, then the top one. An ellipsis stands for them, and leads
/// to the lowest.
fn one_line(
    mut folders: Vec<(String, std::path::PathBuf)>,
    room: f32,
    size: f32,
) -> Vec<(String, std::path::PathBuf)> {
    const LEFT_OUT: &str = "\u{2026}";
    let gap = 2.0 * tk::SPACE_XS + sans_width("›", size);
    let wide = |names: &[(String, std::path::PathBuf)]| -> f32 {
        let names = names.iter().map(|(name, _)| sans_width(name, size) + gap);
        names.sum::<f32>() - gap
    };
    let mut marked = false;
    while folders.len() > 1 && wide(&folders) > room {
        // The mark is second, or first once the top one went too.
        match (marked, folders.len()) {
            (false, 2) => folders[0].0 = LEFT_OUT.into(),
            (false, _) => folders[1].0 = LEFT_OUT.into(),
            (true, 2) if folders[0].0 == LEFT_OUT => {
                // The name itself is cut to the room beside the mark.
                let room = room - wide(&folders[..1]) - gap;
                folders[1].0 = fit_text(&folders[1].0, room, size);
                break;
            }
            (true, 3) => {
                folders.remove(0);
            }
            (true, _) => {
                let (_, lower) = folders.remove(2);
                folders[1].1 = lower;
            }
        }
        marked = true;
    }
    folders
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use iced::advanced::widget::Tree;

    #[test]
    fn a_long_folder_in_the_pane_is_cut_to_its_width() {
        let long = "2026-03-14_Quarterly_Business_Review_EMEA_Region_Final_Approved_by_Legal_v7";
        let name = format!("{long}{long}.pdf");
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 1300.0;
        app.preview = Some(true);
        app.line.text = "q".into();
        app.list
            .put(0, vec![item(&name, &format!("/home/ada/{long}"), "")], 2);
        lay(pane(&app), tk::PANE);
        // The crumb and the heading are cut to the pane's content, and so drawn inside it.
        let inner = tk::PANE - 32.0;
        let crumb = fit_text(long, inner, tk::CAPTION);
        let drawn = lay(
            label(crumb.clone(), tk::CAPTION, Color::BLACK).into(),
            10_000.0,
        );
        assert!(drawn.size().width <= inner, "{crumb}: {:?}", drawn.size());
        let heading = fit_text(&name, inner - 48.0, tk::HEADING);
        let drawn = lay(
            text(heading.clone())
                .size(tk::HEADING)
                .font(SANS_SEMIBOLD)
                .into(),
            10_000.0,
        );
        assert!(
            drawn.size().width <= inner - 48.0,
            "{heading}: {:?}",
            drawn.size()
        );
        assert!(crumb.starts_with("2026-03-14") && crumb.ends_with("_v7") && crumb.contains('…'));
    }

    #[test]
    fn the_folders_over_a_preview_keep_to_one_line() {
        let folders = |path: &str| -> Vec<(String, std::path::PathBuf)> {
            let mut at = std::path::PathBuf::new();
            let mut all = Vec::new();
            for name in path.split(' ') {
                at.push(name);
                all.push((name.to_string(), at.clone()));
            }
            all
        };
        let size = 13.0;
        let cut = |path: &str, room: f32| {
            let all = one_line(folders(path), room, size);
            let names: Vec<String> = all.iter().map(|(name, _)| name.clone()).collect();
            let gap = 2.0 * tk::SPACE_XS + sans_width("›", size);
            let wide: f32 = names.iter().map(|n| sans_width(n, size) + gap).sum();
            assert!(wide - gap <= room, "{names:?}: {wide} in {room}");
            let mark = all.iter().find(|(name, _)| name == "…");
            (names, mark.map(|(_, at)| at.display().to_string()))
        };
        let path = "Home projects dizzy-spell crates interface source";
        let (names, _) = cut(path, 1_000.0);
        assert_eq!(names.join(" "), path);
        let (names, mark) = cut(path, 250.0);
        assert_eq!(names.join(" "), "Home … crates interface source");
        assert_eq!(mark.unwrap(), "Home/projects/dizzy-spell");
        let (names, _) = cut(path, 70.0);
        assert_eq!(names.join(" "), "… source");
        let (names, _) = cut("Home a-very-long-folder-name-that-has-no-room", 120.0);
        assert!(names[0] == "…" && names[1].contains('…'), "{names:?}");
        // One folder alone is cut by the pane.
        assert_eq!(one_line(folders("Home"), 5.0, size).len(), 1);
    }

    /// The list keeps its width as a search goes from close matches alone to none.
    #[test]
    fn the_pane_stays_beside_the_list_whatever_is_found() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        (app.width, app.height) = (1280.0, 800.0);
        app.line.text = "q".into();
        let ground = app.tokens.surface_raised.into_rgba8();
        for close in [Vec::new(), vec![item("quay.pdf", "/home/ada", "q")]] {
            let n = close.len();
            app.list.set_similar(close);
            let rgba = painted(&mut app, 1280.0, 800.0);
            let at = (600 * 1280 + 1280 - 200) * 4;
            assert_eq!(rgba[at..at + 3], ground[..3], "{n} close matches");
        }
    }

    /// On a phone's page the way back is an arrow at the top left, and the type, size and time
    /// share a line under the name. A tablet's pane has a cross, and buttons for the entry, also
    /// where there is a preview.
    #[test]
    fn a_page_goes_back_and_a_tablet_s_pane_has_its_buttons() {
        use iced::Size;
        let (phone, tablet) = (Size::new(411.0, 860.0), Size::new(1200.0, 800.0));
        for size in [phone, tablet] {
            let mut app = touch_window(Default::default(), size, 1.0);
            (app.preview, app.page) = (Some(true), app.paged());
            let path = app.selected_item().expect("an entry").row.path.clone();
            app.shown = Some(std::sync::Arc::new(Preview::of(
                crate::preview::Ask::new(path, 1, 0, false),
                sheet_body("a cell"),
            )));
            let says = |app: &App, what: &str| {
                let heard = heard(app, size);
                heard.nodes.iter().any(|(_, n)| n.label() == Some(what))
            };
            let texts = texts(&app, size);
            let has = |what: &str| texts.iter().any(|s| s == what);
            let one_line = |s: &String| s.starts_with("Text \u{b7} 121 KB \u{b7} ");
            if size == phone {
                assert!(says(&app, "Back to results") && !says(&app, "Hide preview"));
                assert!(texts.iter().any(one_line), "{texts:?}");
                assert!(!has("Modified") && has("Open"), "{texts:?}");
                let mut live = Live::new(app);
                let top = crate::view::results_top(&live.app);
                live.press(28.0, top + 28.0);
                live.release();
                assert!(!live.app.page_shown(), "the arrow goes back to the list");
            } else {
                assert!(says(&app, "Hide preview") && !says(&app, "Back to results"));
                for what in ["Modified", "Size", "Open", "Show in folder"] {
                    assert!(has(what), "{what}: {texts:?}");
                }
            }
        }
    }

    /// While a slow file is read the box its preview will stand in is there, empty; not for one
    /// that may turn out to have none.
    #[test]
    fn the_box_stays_while_a_slow_file_is_read() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        (app.width, app.height) = (1280.0, 800.0);
        app.line.text = "q".into();
        let t = app.tokens;
        for (name, ground) in [("scan.pdf", t.surface), ("setup.exe", t.surface_raised)] {
            app.list.put(0, vec![item(name, "/home/ada", "")], 2);
            assert!(app.pane_waits());
            let rgba = painted(&mut app, 1280.0, 800.0);
            let at = (600 * 1280 + 1280 - 200) * 4;
            assert_eq!(rgba[at..at + 3], ground.into_rgba8()[..3], "{name}");
        }
    }

    #[test]
    fn the_back_gesture_keeps_the_pages_state() {
        // The page sits in the same place in the tree while Android's back gesture draws it
        // aside, so its scroll positions survive the swipe and a swipe let go short.
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.first.saved.clear();
        app.width = 400.0;
        app.list.height = 600.0;
        app.list.set_total(5);
        app.list.put(
            0,
            (0..5)
                .map(|i| item(&format!("notes-{i}.txt"), "/home/ada", ""))
                .collect(),
            list::PAGE,
        );
        app.page = true;
        assert!(app.page_shown());
        let mut tree = Tree::new(window(&app).as_widget());
        let before = states(&tree);
        assert!(!before.is_empty());
        for back in [Some((0.5, true)), Some((0.8, false)), None] {
            app.back = back;
            tree.diff(window(&app).as_widget());
            let lost = lost(&before, &tree);
            assert_eq!(lost, 0, "{back:?}: of {} states", before.len());
        }
    }

    /// The soft keyboard takes the bar from a phone on its side: the entry's buttons are in the
    /// pane then, whole and whatever it has to show, and a preview stays where it was scrolled to.
    #[test]
    fn a_short_window_has_the_actions_in_its_pane() {
        use iced::Size;
        // What the keyboard leaves of a phone 360 high.
        let (long, low) = (Size::new(860.0, 411.0), Size::new(860.0, 135.0));
        let mut app = touch_window(Default::default(), long, 1.0);
        app.preview = Some(true);
        let path = app.selected_item().expect("an entry").row.path.clone();
        let shows = |body| {
            Some(std::sync::Arc::new(Preview::of(
                crate::preview::Ask::new(path.clone(), 1, 0, false),
                body,
            )))
        };
        app.shown = shows(sheet_body("a cell"));
        assert!(app.entry_bar());
        let mut tree = Tree::new(pane(&app).as_widget());
        let before = states(&tree);
        let _ = app.update(Message::Resized(low));
        assert!(app.short() && !app.entry_bar());
        tree.diff(pane(&app).as_widget());
        let kept = states(&tree);
        let _ = app.update(Message::Resized(long));
        tree.diff(pane(&app).as_widget());
        // The grid's own state is as it was, whatever went from over it.
        let last = |states: &[usize]| *states.last().expect("a state");
        assert_eq!(last(&before), last(&kept));
        assert_eq!(last(&before), last(&states(&tree)));

        let opens = |app: App, size: Size| {
            let shown = placed(&app, size);
            let at = shown.iter().rev().find(|(s, _)| s == "Open").expect("Open");
            let at = at.1;
            let mut live = Live::new(app);
            let edge = at.center_y() + tk::sizes().control / 2.0;
            assert!(edge <= size.height, "{at:?}");
            live.press(at.center_x(), edge - 2.0);
            let done = live.release();
            assert!(done.iter().any(|m| matches!(m, Message::Open)), "{done:?}");
            live.app
        };
        let _ = app.update(Message::Resized(low));
        let mut app = opens(app, low);
        app.shown = shows(Body::Note("Nothing to preview".into()));
        let mut app = opens(app, low);
        // A page, on a smaller phone.
        let low = Size::new(640.0, 135.0);
        let _ = app.update(Message::Resized(low));
        app.page = true;
        assert!(app.short() && app.paged());
        opens(app, low);
    }
}
