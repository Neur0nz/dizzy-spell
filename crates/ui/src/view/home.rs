//! The first view, the welcome, and the banners over the list.

use super::rows::NAME_ROOM_EMS;
use super::*;
use iced::widget::column;

/// The first view's height with all of it on screen: its lines, a heading over each kind of
/// them, and the hint under them. (Without the welcome, which only the full window shows.)
pub(crate) fn home_height(app: &App) -> f32 {
    let entries = app.home_entries();
    let saved = |h: &Home| matches!(h, Home::Saved(_));
    let kinds = usize::from(entries.iter().any(saved)) + usize::from(!entries.iter().all(saved));
    let caption = tk::line(tk::CAPTION);
    entries.len() as f32 * tk::sizes().row
        + kinds as f32 * (tk::SPACE_MD + caption + tk::SPACE_XS)
        + HINT_PAD.top
        + caption
        + HINT_PAD.bottom
        + 2.0 * tk::LIST_PAD
}

/// Around the hint under the first view's lines.
const HINT_PAD: Padding = Padding {
    top: tk::SPACE_LG,
    right: 0.0,
    bottom: tk::SPACE_SM,
    left: tk::ROW_PAD,
};

/// The first view: saved filters, then recently opened entries. Enter uses the highlighted
/// line; typing searches.
pub(crate) fn home(app: &App, width: f32) -> El<'_> {
    let t = app.tokens;
    let (row_w, inner) = row_width(width, tk::content_max());
    // On a touch screen no line is highlighted: a tap uses the line it lands on.
    let at = app
        .home_line()
        .filter(|_| !crate::system::touch() || app.keyed);
    let sz = tk::sizes();
    // A phone has no width for a name beside its folder and its time, and its results have two
    // lines a row: so do these.
    let phone = app.phone() && !app.short();
    let high = if phone {
        sz.row_tall - tk::SPACE_MD
    } else {
        sz.row
    };
    let lead = app.lead();
    // What a line starts with, and its end.
    type Halves = (El<'static>, Option<El<'static>>);
    let two_lines = |icon: El<'static>, name: Halves, under: Halves| {
        let whole = |(start, end): Halves| {
            row![container(start).width(Length::Fill).clip(true)]
                .extend(end)
                .spacing(COL_GAP)
                .align_y(Alignment::Center)
        };
        let lines = column![whole(name), whole(under)].spacing(tk::SPACE_XXS);
        row![container(icon).center_x(lead), lines]
            .spacing(COL_GAP)
            .align_y(Alignment::Center)
            .into()
    };
    let heading = |s: &'static str| -> El<'static> {
        container(label(s, sz.caption, t.ink_faint))
            .padding(Padding {
                top: tk::SPACE_MD,
                bottom: tk::SPACE_XS,
                left: tk::ROW_PAD,
                right: tk::ROW_PAD,
            })
            .into()
    };
    let line = |i: usize, on: bool, content: El<'static>| -> El<'static> {
        let b = button(mid(content))
            .height(high)
            .width(Length::Fill)
            .padding([0.0, tk::ROW_PAD])
            .on_press(Message::HomeClick(i))
            .flat_row(t, tk::RADIUS_MD, on);
        let b = crate::a11y::line(b, Role::ListItem, on, "");
        let b = with_mark(t, b, high, on);
        mouse_area(b).on_right_press(Message::HomeMenu(i)).into()
    };
    let mut list = column![];
    let mut last = None;
    // A line's room for its name and folder (or description). A narrow window's (a phone's)
    // time column is the result rows' short one.
    let date_w = match app.narrow() {
        true => short_date(sz),
        false => long_date(sz),
    };
    let room = (inner - sz.icon - date_w - 3.0 * COL_GAP).max(0.0);
    // On a phone, the whole line under the name's.
    let line_room = (inner - lead - COL_GAP).max(0.0);
    for (i, h) in app.home_entries().into_iter().enumerate() {
        let on = at == Some(h);
        let font = if on { SANS_SEMIBOLD } else { sans() };
        match h {
            Home::Saved(k) => {
                if !matches!(last, Some(Home::Saved(_))) {
                    list = list.push(heading("Saved filters"));
                }
                let s = &app.first.saved[k];
                if phone {
                    let name = fit_text(&data::shown(&s.name), line_room, sz.body);
                    let what = data::shown(&s.described()).into_owned();
                    let what = cut_text(&what, line_room, Cut::End, |s| sans_width(s, sz.caption));
                    let content = two_lines(
                        icon(icons::funnel(t.ink_muted), sz.icon),
                        (label(name, sz.body, t.ink).font(font).into(), None),
                        (label(what, sz.caption, t.ink_faint).into(), None),
                    );
                    list = list.push(line(i, on, content));
                    last = Some(h);
                    continue;
                }
                // A saved filter's line has no time: its words take that column's room too.
                let room = room + date_w;
                let name = fit_text(&data::shown(&s.name), room * tk::NAME_SHARE, sz.body);
                let what = s.described();
                let left = room - sans_width(&name, sz.body);
                let what = cut_text(&data::shown(&what), left, Cut::End, |s| {
                    sans_width(s, sz.caption)
                });
                list = list.push(line(
                    i,
                    on,
                    row![
                        icon(icons::funnel(t.ink_muted), tk::sizes().icon),
                        label(name, sz.body, t.ink).font(font),
                        container(label(what, sz.caption, t.ink_faint))
                            .width(Length::Fill)
                            .clip(true),
                    ]
                    .spacing(COL_GAP)
                    .align_y(Alignment::Center)
                    .into(),
                ));
            }
            Home::Opened(k) => {
                if !matches!(last, Some(Home::Opened(_))) {
                    list = list.push(heading("Suggested"));
                }
                let o = &app.recent()[k];
                let name = o
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| o.path.display().to_string());
                let name = data::shown(&name).into_owned();
                // A pinned entry never used has no time to show. The short time column takes the
                // short form, as a result row's does.
                let when = match o.at {
                    0 => String::new(),
                    at if app.narrow() => data::when_short(at),
                    at => data::when(at),
                };
                let ext = o
                    .path
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                let folder = o
                    .path
                    .parent()
                    .map(|p| data::shown(&p.display().to_string()).into_owned())
                    .unwrap_or_default();
                if phone {
                    let when_w = when.chars().count() as f32 * MONO_EM * sz.caption;
                    let beside = line_room - when_w.ceil() - COL_GAP;
                    let when: El = mono(when, t.ink_muted).size(sz.caption).into();
                    // Under the name where that has too little room beside it, as in the results.
                    let above = beside >= NAME_ROOM_EMS * sz.body;
                    let (name_room, folder_room) = if above {
                        (beside, line_room)
                    } else {
                        (line_room, beside)
                    };
                    let name = fit_text(&name, name_room, sz.body);
                    let name = label(data::name_shown(&name).into_owned(), sz.body, t.ink);
                    let folder = o.path.parent().map(data::place_path).unwrap_or_default();
                    let folder = folder_label(&data::shown(&folder), folder_room, t.ink_faint);
                    let (name_end, folder_end) = if above {
                        (Some(when), None)
                    } else {
                        (None, Some(when))
                    };
                    let content = two_lines(
                        file_icon(t, &o.path, o.is_dir, &ext),
                        (name.font(font).into(), name_end),
                        (folder.into(), folder_end),
                    );
                    list = list.push(line(i, on, content));
                    last = Some(h);
                    continue;
                }
                let name = fit_text(&name, room * tk::NAME_SHARE, tk::sizes().body);
                let left = room - sans_width(&name, sz.body);
                let name = data::name_shown(&name).into_owned();
                let folder = folder_label(&folder, left, t.ink_faint);
                list = list.push(line(
                    i,
                    on,
                    row![
                        file_icon(t, &o.path, o.is_dir, &ext),
                        label(name, tk::sizes().body, t.ink).font(font),
                        container(folder).width(Length::Fill).clip(true),
                        container(mono(when, t.ink_muted).size(sz.caption))
                            .width(date_w)
                            .align_x(Alignment::End),
                    ]
                    .spacing(COL_GAP)
                    .align_y(Alignment::Center)
                    .into(),
                ));
            }
        }
        last = Some(h);
    }
    // On a touch screen the lines are there to tap, which nothing needs to say.
    if !crate::system::touch() {
        let hint = if app.line.text.starts_with('@') {
            "Enter or Tab uses the highlighted filter"
        } else {
            "Type to search everything, or @ and a name for a saved filter"
        };
        list = list.push(container(label(hint, sz.caption, t.ink_faint)).padding(HINT_PAD));
    }
    if app.welcome && !app.summon {
        list = column![welcome(app), list].spacing(tk::SPACE_SM);
    }
    let list = container(list.width(row_w)).padding(tk::LIST_PAD);
    // With an id, so that the summon window can bring it back to the top as it shows again.
    crate::touch::pan(thin_scrollable(t, list).id(app.results_id()))
}

/// The first-start welcome over the first view: the one thing to learn (the shortcut), what
/// is indexed, and the two settings people change first. Put away with its cross, for good.
/// Where no shortcut works (Android, or one that could not be set, as on Wayland), it says
/// to type here instead, and points to why when there is a setting to look at.
fn welcome(app: &App) -> El<'_> {
    let t = app.tokens;
    let sz = tk::sizes();
    let summons = !cfg!(target_os = "android") && app.hotkey.trouble.is_none();
    let headline: El<'_> = if summons {
        let keys = row(app
            .hotkey
            .words
            .split('+')
            .map(|k| kbd(t, k.trim()))
            .collect::<Vec<_>>())
        .spacing(tk::SPACE_XXS)
        .align_y(Alignment::Center);
        row![
            label("Press", tk::BODY, t.ink).font(SANS_SEMIBOLD),
            keys,
            label("in any app to search from anywhere.", tk::BODY, t.ink).font(SANS_SEMIBOLD),
        ]
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center)
        .into()
    } else {
        label("Type a name to find any file or folder.", sz.body, t.ink)
            .font(SANS_SEMIBOLD)
            .wrapping(Wrapping::WordOrGlyph)
            .into()
    };
    let what = crate::bar::roots_label(app);
    let indexing = if crate::bar::walking(app) {
        format!("Indexing {what} now; you can search while it runs.")
    } else {
        format!("Searching {what}. Add or leave out folders any time.")
    };
    let action = |words: &'static str, msg: Message| {
        quiet_at(t, label(words, sz.caption, t.spell), false, msg, sz.control)
    };
    let touch = crate::system::touch();
    let close_box = sz.target;
    let mark = if touch { tk::SPACE_LG } else { MARK };
    let close = button(mid(icon(icons::cross(t.ink_muted), mark)))
        .width(close_box)
        .height(close_box)
        .padding([0.0, (close_box - mark) / 2.0])
        .on_press(Message::DismissWelcome)
        .flat_eased(t, tk::RADIUS_SM, false);
    let close = crate::a11y::named(close, Role::Button, "Close");
    let shortcut = if summons {
        Some("Change shortcut")
    } else if crate::settings::Section::Summon.on_page() {
        // The Shortcut section says why, and another key may be free where this one was not.
        Some("Why is there no shortcut?")
    } else {
        None
    };
    let actions = row(shortcut
        .map(|words| {
            action(
                words,
                Message::OpenSettingsAt(crate::settings::Section::Summon),
            )
        })
        .into_iter()
        .chain([action(
            "Choose folders",
            Message::OpenSettingsAt(crate::settings::Section::Folders),
        )]))
    .spacing(tk::SPACE_XS);
    // The words wrap inside the card, at any text size.
    let body = column![
        headline,
        label(indexing, sz.caption, t.ink_muted).wrapping(Wrapping::WordOrGlyph),
        // The buttons' words line up with the text above.
        container(actions.wrap()).padding(Padding::ZERO.left(-tk::SPACE_MD))
    ]
    .spacing(tk::SPACE_XS);
    // A finger's cross brings its own room, and is level with the headline.
    let (top, level) = if touch {
        (
            tk::SPACE_XS,
            ((close_box - tk::line(sz.body)) / 2.0).max(0.0),
        )
    } else {
        (tk::SPACE_LG, 0.0)
    };
    let body = container(body.width(Length::Fill)).padding(Padding::ZERO.top(level));
    container(
        row![body, close]
            .spacing(tk::SPACE_MD)
            .align_y(Alignment::Start),
    )
    .padding(Padding {
        top,
        bottom: tk::SPACE_SM,
        left: tk::ROW_PAD + tk::SPACE_XS,
        right: tk::SPACE_SM,
    })
    .style(styles::banner(t))
    .into()
}

/// While the app may not read the files (Android, before "All files access" is allowed), a
/// card over the results that says so and opens the system's page for it: the index is next
/// to empty then, and every search found "No matches" with no word of why.
pub(crate) fn files_banner(app: &App) -> El<'_> {
    if crate::system::files_allowed() {
        return or_empty(None);
    }
    let t = app.tokens;
    let sz = tk::sizes();
    let allow = primary(t, "Allow access", sz.caption, sz.target, Message::AskFiles);
    let body = said(
        t,
        "Allow access to your files",
        "Android lets Dizzy Spell read the files on this phone only once you allow it. \
         Until then there is nothing to search.",
    )
    .push(container(allow).padding(Padding::ZERO.top(tk::SPACE_SM)));
    container(
        container(body)
            .width(Length::Fill)
            .padding([tk::SPACE_LG, tk::ROW_PAD + tk::SPACE_XS])
            .style(styles::banner(t)),
    )
    .padding([tk::SPACE_SM, tk::LIST_PAD])
    .into()
}

/// Under the results of a search inside files that took long: keep its folder ready, so that the
/// next one does not (`appcore::inside::Slow`). A short window has no room for it beside a
/// result: it waits until the soft keyboard goes.
pub(crate) fn slow_banner(app: &App) -> El<'_> {
    let Some(slow) = app.run.slow.as_ref().filter(|_| !app.short()) else {
        return or_empty(None);
    };
    let t = app.tokens;
    let yes = slow_yes(slow);
    let msg = match &slow.folder {
        Some(f) => Message::KeepReady(f.clone(), true),
        None => {
            let open = Message::OpenSettingsAt(crate::settings::Section::Inside);
            match app.summon {
                true => Message::Shell(crate::ForShell::InFull(Box::new(open))),
                false => open,
            }
        }
    };
    let (caption, high) = (tk::sizes().caption, tk::sizes().control);
    if crate::system::touch() && app.paged() {
        // Its words over its buttons: a phone held upright has no room for them beside those.
        let words = text(slow.words()).size(caption).font(sans()).color(t.ink);
        let no = label(SLOW_NO, caption, t.ink);
        let ways = row![
            primary(t, yes, caption, high, msg),
            quiet_at(t, no, false, Message::NotNow, high),
        ]
        .spacing(tk::SPACE_SM);
        return container(column![words, ways].spacing(tk::SPACE_MD))
            .width(Length::Fill)
            .padding([tk::SPACE_LG, tk::SPACE_XL])
            .style(styles::solid(t.surface_raised))
            .into();
    }
    let words = slow_lines(slow, app.width).join("\n");
    let words = text(words).size(caption).font(sans()).color(t.ink);
    let line = row![
        words.width(Length::Fill),
        primary(t, yes, caption, high, msg),
        quiet_at(
            t,
            label(SLOW_NO, caption, t.ink),
            false,
            Message::NotNow,
            high
        ),
    ]
    .spacing(tk::SPACE_SM)
    .align_y(Alignment::Center);
    container(line)
        .width(Length::Fill)
        .padding(SLOW_PAD)
        .style(styles::solid(t.surface_raised))
        .into()
}

/// How high that offer is; 0 without one.
pub(crate) fn slow_height(app: &App) -> f32 {
    app.run.slow.as_ref().map_or(0.0, |slow| {
        let lines = slow_lines(slow, app.width).len() as f32;
        let words = lines * tk::line(tk::sizes().caption);
        words.max(tk::sizes().control) + SLOW_PAD.top + SLOW_PAD.bottom
    })
}

/// Its words, in the lines they show in, in a window `width` wide.
fn slow_lines(slow: &appcore::inside::Slow, width: f32) -> Vec<String> {
    let caption = tk::sizes().caption;
    let button = |words| sans_width(words, caption) * SEMIBOLD_WIDER + 2.0 * tk::SPACE_MD;
    let buttons = button(slow_yes(slow)) + button(SLOW_NO) + 2.0 * tk::SPACE_SM;
    let room = width - SLOW_PAD.left - SLOW_PAD.right - 2.0 * SUMMON_EDGE - buttons;
    wrap_text(&slow.words(), room, caption)
}

/// What takes the offer, and what declines it.
fn slow_yes(slow: &appcore::inside::Slow) -> &'static str {
    match slow.folder {
        Some(_) => "Keep it ready",
        None => "Choose folders",
    }
}
const SLOW_NO: &str = "Not now";

const SLOW_PAD: Padding = Padding {
    top: tk::SPACE_SM,
    right: tk::ROW_PAD + tk::SPACE_XS,
    bottom: tk::SPACE_SM,
    left: tk::ROW_PAD + tk::SPACE_XS,
};

/// How much wider than `sans_width` says semibold words may be.
const SEMIBOLD_WIDER: f32 = 1.1;

/// While another app waits for a file (`App::pick`), a line over the results that says which
/// app and goes back to it. On the preview page of a file, its button chooses that file: the
/// page shows no list to tap.
pub(crate) fn pick_banner(app: &App) -> El<'_> {
    let Some(pick) = &app.pick else {
        return or_empty(None);
    };
    let t = app.tokens;
    let words = match &pick.app {
        Some(name) => format!("Choose a file for {}", data::isolated(name)),
        None => "Choose a file".into(),
    };
    let choose = app.page_shown() && app.selected_item().is_some_and(|i| !i.row.is_dir);
    let action = |words, msg| {
        button(mid(
            label(words, tk::sizes().caption, t.ink).font(SANS_SEMIBOLD)
        ))
        .height(tk::sizes().target)
        .padding([0.0, tk::SPACE_MD])
        .on_press(msg)
    };
    let mut said = column![text(words)
        .size(tk::sizes().caption)
        .font(SANS_SEMIBOLD)
        .color(t.ink)]
    .width(Length::Fill);
    // Why the app did not get the file tapped. (A phone's bottom bar has no messages, and its card
    // for them would say it a second time: `footer::message`.)
    if let Some(why) = &app.notice {
        said = said.push(
            text(why)
                .size(tk::sizes().caption)
                .font(sans())
                .color(t.ink_muted),
        );
    }
    let mut line = row![said].spacing(tk::SPACE_SM).align_y(Alignment::Center);
    line = line.push(action("Cancel", Message::GiveUpPick(pick.id)).flat_eased(
        t,
        tk::RADIUS_SM,
        false,
    ));
    if choose {
        line = line.push(action("Choose", Message::Open).secondary_eased(t, tk::RADIUS_SM));
    }
    container(line)
        .width(Length::Fill)
        .padding([tk::SPACE_XS, tk::ROW_PAD + tk::SPACE_XS])
        .style(styles::solid(t.surface_raised))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use iced::Size;

    /// iced's columns leave out a child of a fixed height of 0, and what follows it in the window
    /// would lose its state as a banner comes.
    #[test]
    fn a_banner_that_does_not_show_keeps_its_place() {
        let app = App::blank(engine::Engine::new(Vec::new()));
        for banner in [files_banner(&app), pick_banner(&app), slow_banner(&app)] {
            assert!(!banner.as_widget().size_hint().is_void());
        }
    }

    /// On a phone a suggested file's name has the line, with its folder under it as a result's, and
    /// a saved filter says all it does. Nothing there tells of keys.
    #[test]
    fn a_phone_s_first_view_shows_whole_names() {
        let size = Size::new(411.0, 860.0);
        let mut app = touch_window(Default::default(), size, 1.0);
        app.line.text.clear();
        assert!(app.home() && app.phone());
        let name = "Boarding pass TLV to LIS.pdf";
        app.first.suggested = vec![crate::store::Opened {
            path: format!("/home/ada/Documents/{name}").into(),
            at: 1_700_000_000,
            is_dir: false,
        }];
        let placed = placed(&app, size);
        let at = |what: &str| {
            let found = placed.iter().find(|(s, _)| s == what);
            found.unwrap_or_else(|| panic!("{what}: {placed:?}")).1
        };
        let (name, folder) = (at(name), at("/home/ada/Documents"));
        assert!(folder.y >= name.y + name.height && folder.x == name.x);
        for saved in &app.first.saved {
            let (name, what) = (at(&saved.name), at(&saved.described()));
            assert!(what.y >= name.y + name.height && what.x == name.x);
        }
        let keys = |s: &str| ["Enter", "Esc", "Tab"].iter().any(|k| s.contains(k));
        assert!(!placed.iter().any(|(s, _)| keys(s)), "{placed:?}");
    }

    /// The offer to keep a folder ready leaves a phone's results their room: it waits while the
    /// soft keyboard has it, and its buttons are beside its words where the phone is on its side.
    #[test]
    fn the_offer_leaves_a_phone_its_results() {
        for (width, height, high) in [
            (411.0, 860.0, 150.0),
            (860.0, 411.0, 70.0),
            (640.0, 170.0, 0.0),
        ] {
            let size = Size::new(width, height);
            let mut app = touch_window(Default::default(), size, 1.0);
            app.run.slow = Some(appcore::inside::Slow {
                files: 1_234,
                took: appcore::inside::SLOW,
                folder: Some("/home/ada/Documents".into()),
            });
            let offer = lay(slow_banner(&app), width).size().height;
            assert!(offer <= high, "{width}: {offer}");
            let shown = placed(&app, size);
            let no = shown.iter().find(|(s, _)| s == SLOW_NO);
            assert_eq!(no.is_some(), high > 0.0, "{width}");
            assert!(no.is_none_or(|(_, at)| at.x + at.width <= width), "{no:?}");
        }
    }

    /// The time of what was opened is the last thing in its line and ends where the line does,
    /// however long it is in words.
    #[test]
    fn times_end_in_line_in_the_first_view() {
        for width in [720.0, 1000.0, 1900.0] {
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            app.width = width;
            app.first.saved.clear();
            let day = |i: i64| crate::store::Opened {
                path: format!("/home/ada/plan-{i}.txt").into(),
                at: oskit::now() - i * 86_400,
                is_dir: false,
            };
            app.first.suggested = (0..3).map(day).collect();
            let (_, inner) = row_width(width, tk::content_max());
            let end = tk::LIST_PAD + tk::ROW_PAD + inner;
            let texts = placed_in(view(&app), Size::new(width, 700.0));
            for i in 0..3 {
                let at = day(i).at;
                let words = match width < tk::NARROW {
                    true => data::when_short(at),
                    false => data::when(at),
                };
                let (_, is) = texts.iter().find(|(s, _)| *s == words).expect("its time");
                let off = is.x + is.width - end;
                assert!(off.abs() < 0.5, "{width}, {words}: {off}");
            }
        }
    }

    /// The first view needs no scrollbar in the summon window, and leaves no hole under it.
    #[test]
    fn the_summoned_window_fits_its_first_view() {
        let used = |i: i64| crate::store::Opened {
            path: format!("/home/ada/plan-{i}.txt").into(),
            at: i,
            is_dir: false,
        };
        for (saved, opened) in [(4, 0), (4, 3), (0, 4)] {
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            app.summon = true;
            app.width = crate::shell::SUMMON.width;
            app.first.saved.truncate(saved);
            assert_eq!(app.first.saved.len(), saved);
            app.first.suggested = (0..opened).map(used).collect();
            let high = app.summon_height();
            assert!((240.0..460.0).contains(&high), "{high}");
            let texts = placed_in(view(&app), Size::new(app.width, high));
            let hint = texts.iter().find(|(s, _)| s.starts_with("Type to search"));
            let (_, hint) = hint.expect("the hint");
            let end = hint.y + hint.height + HINT_PAD.bottom + tk::LIST_PAD;
            let bar = high - SUMMON_EDGE - crate::bar::height(&app);
            // Each line of text is counted as whole pixels, so there may be a few more.
            let over = bar - end;
            assert!(
                (0.0..=3.0).contains(&over),
                "{saved}, {opened}: {end}, {bar}"
            );
        }
    }
}
