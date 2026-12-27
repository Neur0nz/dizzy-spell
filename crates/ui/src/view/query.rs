//! The query line and what stands under it: the other reading, and suggestions.

use super::*;
use crate::ease::Glyph;
use crate::field::Field;
use crate::suggest::{Offer, Source};

/// The widest a filter's value is shown in the query line, and its whole token.
const CHIP_VALUE: f32 = 180.0;
const CHIP_MAX: f32 = 260.0;

/// The least a phone's filter tokens leave of the query line for its words, and the least of a
/// token's value that says anything.
const WORDS_LEAST: f32 = 72.0;
const VALUE_LEAST: f32 = 40.0;

/// How wide a token is around its value.
fn token_frame(kind: &str) -> f32 {
    let words = sans_width(kind, tk::sizes().caption);
    words + crate::bar::mark() + 2.0 * tk::SPACE_SM + 2.0 * tk::SPACE_MD
}

/// How wide the values of a phone's filter tokens may be, `None` where the query line has no room
/// for the tokens beside what is typed (one alone is cut to its room first).
fn token_values(app: &App) -> Option<f32> {
    let c = tk::sizes().caption;
    let filters = app.line.filters.iter();
    let filters = filters.map(|f| (f.kind.label(), data::shown(&f.value()).into_owned()));
    let scope = app.line.scope.iter().map(|p| ("in", scope_name(p)));
    let all: Vec<(&str, String)> = filters.chain(scope).collect();
    let clear = if app.line.text.is_empty() {
        0.0
    } else {
        tk::sizes().target + tk::SPACE_MD
    };
    let filter = sans_width("Filter", c) + crate::bar::mark() + tk::SPACE_SM + 2.0 * tk::SPACE_MD;
    let rest = EDGE + tk::CONTROL + WORDS_LEAST + clear + filter + tk::SPACE_LG;
    let room = app.width - rest - 2.0 * tk::SPACE_MD;
    // (Semibold, a value is a little wider than `sans_width` says.)
    let needs = |value: &str| sans_width(value, c) * 1.05;
    if let [(kind, value)] = all.as_slice() {
        let most = (room - tk::SPACE_MD - token_frame(kind)).min(CHIP_VALUE);
        return (most >= needs(value).min(VALUE_LEAST)).then_some(most);
    }
    let wide = |(kind, value): &(&str, String)| {
        tk::SPACE_MD + token_frame(kind) + needs(value).min(CHIP_VALUE)
    };
    (all.iter().map(wide).sum::<f32>() <= room).then_some(CHIP_VALUE)
}

/// A folder as its token names it.
fn scope_name(folder: &std::path::Path) -> String {
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.display().to_string());
    data::shown(&name).into_owned()
}

/// A filter token in the query line: its kind, its value in at most `most` pixels and a cross
/// that removes it.
fn token<'a>(t: Tokens, kind: &'a str, value: String, most: f32, remove: Message) -> El<'a> {
    // A screen reader reads the whole value, not the cut one.
    let spoken = format!("Remove filter {kind} {value}");
    let s = tk::sizes();
    let value = fit_text(&value, most, s.caption);
    // A folder value reads left to right, folder by folder (see `data::ltr_path`).
    let value = data::ltr_path(&value).into_owned();
    let chip = button(mid(row![
        label(kind, s.caption, t.ink_muted),
        label(value, s.caption, t.ink).font(SANS_SEMIBOLD),
        icon(icons::cross(t.ink_muted), crate::bar::mark()),
    ]
    .spacing(tk::SPACE_SM)
    .align_y(Alignment::Center)))
    .height(s.control)
    .padding([0.0, tk::SPACE_MD])
    .on_press(remove)
    .style(styles::chip(t, tk::RADIUS_SM));
    let chip = crate::a11y::named(chip, Role::Button, spoken);
    // However the estimate errs, the query field and the Filter button keep their room.
    container(chip).max_width(CHIP_MAX).clip(true).into()
}

/// The search glass that leads the query line: the app's spiral wand without its tile. Under
/// the pointer it wakes: it grows a little, brightens and (on the GPU renderer) tilts.
fn search_glass<'a>(t: Tokens) -> El<'a> {
    let (rest, lit) = styles::glass(t);
    let rest = Glyph {
        size: GLASS,
        color: rest,
        tilt: 0.0,
    };
    let lit = Glyph {
        size: GLASS + GLASS_GROWS,
        color: lit,
        tilt: if gpu() { -0.22 } else { 0.0 },
    };
    crate::ease::waking(icons::glass(), tk::CONTROL, rest, lit)
}

/// The search glass at rest, and how much it grows under the pointer.
const GLASS: f32 = 18.0;
const GLASS_GROWS: f32 = 3.0;

/// The filter words of the query as the field marks them.
fn query_marks(app: &App, typed: &str) -> Vec<crate::field::Mark> {
    // The words after `ps:` are of programs, those after `settings:` of pages, and no filters.
    let list = match app.asks_pages() {
        Some(pages) => Some(pages.name),
        None if app.procs.is_some() => appcore::procs::ask(typed).map(|a| a.name),
        None => None,
    };
    if list.is_some() || app.procs.is_some() {
        let mark = list.map(|(start, end)| crate::field::Mark {
            word: start..typed.trim_end().len(),
            names_end: end,
        });
        return mark.into_iter().collect();
    }
    engine::query::filter_words(typed)
        .into_iter()
        .map(|f| crate::field::Mark {
            word: f.word,
            names_end: f.names_end,
        })
        .collect()
}

pub(crate) fn query_line(app: &App) -> El<'_> {
    let t = app.tokens;
    // The glass and the filter tokens share one cell, so the field stays the line's second
    // child: iced keeps a widget's state by its place in the tree, and a token added before
    // the field (Tab or Right taking a filter) would otherwise take its focus away.
    let mut lead = row![search_glass(t)]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center);

    // Every active filter is a token before the words. Past three, the rest fold into one
    // "+N filters" token that opens the Filter menu. Where a phone has no room for them, the
    // Filter button says how many there are (`folded`).
    let total = app.line.filters.len() + usize::from(app.line.scope.is_some());
    let values = if app.phone() {
        token_values(app)
    } else {
        Some(CHIP_VALUE)
    };
    let shown = match values {
        None => 0,
        _ if total > 3 => 2,
        _ => total,
    };
    let most = values.unwrap_or(0.0);
    let folded = total > 0 && shown == 0;
    let (settling, settle) = &app.motion.token;
    for f in app.line.filters.iter().take(shown) {
        // A token just added fades in as it settles.
        let t = if *settling == Some(f.kind) && settle.moving(app.now) {
            t.faded(settle.at(app.now))
        } else {
            t
        };
        lead = lead.push(token(
            t,
            f.kind.label(),
            data::shown(&f.value()).into_owned(),
            most,
            Message::RemoveFilter(f.kind),
        ));
    }
    if total > shown && !folded {
        let words = format!("+{} filters", total - shown);
        lead = lead.push(
            button(mid(label(words, tk::sizes().caption, t.ink)))
                .height(tk::sizes().control)
                .padding([0.0, tk::SPACE_MD])
                .on_press(Message::OpenMenu(MenuKind::Filter))
                .secondary_eased(t, tk::RADIUS_SM),
        );
    }
    if let Some(folder) = app.line.scope.as_ref().filter(|_| shown == total) {
        let chip = token(t, "in", scope_name(folder), most, Message::ClearScope);
        let whole = data::shown(&folder.display().to_string()).into_owned();
        lead = lead.push(tip(t, chip, whole, tooltip::Position::Bottom));
    }

    // Looked up once for all that show them: each look reads through the past searches.
    let offered = app.suggestions();
    // None in grey while Tab steps through them: one is written in.
    let ghost = offered
        .as_ref()
        .filter(|(_, _, cycling)| !cycling)
        .and_then(|(offer, ..)| offer.ghost(&app.line.text));

    // A pasted paragraph separator would crash the text shaper (see `data::typed`).
    let typed = data::typed(&app.line.text);
    let what = match app.space {
        Some(_) => "Search, to size only what it finds",
        None => "Search files",
    };
    let input = Field::new(what, &typed)
        .id(app.query_id())
        .ghost(ghost.map(|g| (g.to_string(), Message::TakeGhost)))
        .on_input(Message::QueryChanged)
        .before((total > 0).then_some(Message::TakeBack))
        // The results' own keys; what they are of is chosen without leaving the field. The disk
        // space window's list has the focus itself.
        .after(app.space.is_none().then_some(|shift| {
            Message::Key(match shift {
                true => appcore::keys::Press::ShiftDelete,
                false => appcore::keys::Press::Delete,
            })
        }))
        // Each filter typed as text (`content:"my text"`) reads as one piece, apart from the
        // words around it, as the tokens before the field do.
        .marks(
            &match app.no_search() {
                true => Vec::new(),
                false => query_marks(app, &typed),
            },
            styles::query_marks(t, app.typed_found_nothing()),
        )
        // A search box, not a terminal: filter tokens keep the mono face.
        .font(sans())
        .size(query_size())
        .padding(0)
        .width(Length::Fill)
        .style(styles::query_field(t, app.typed_found_nothing()));
    let input = crate::a11y::named(input, Role::TextInput, what);
    let mut r = row![lead, input]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center);
    // A touch screen's search field clears with one tap, as every Android search field
    // does; a keyboard has Esc. The disk space window is used with the mouse as much.
    if (crate::system::touch() || app.space.is_some()) && !app.line.text.is_empty() {
        r = r.push(clear_words(t));
    }
    let reserve = reading_room(app);
    let hint = offered.is_some() || crate::filters::pending_names(&app.line.text).is_some();
    let above = reserve.then(|| reading_line(app, offered)).flatten();
    if let Some(o) = app
        .readings
        .other
        .as_ref()
        .filter(|_| above.is_some() && !hint)
    {
        r = r.push(layout_tag(t, &o.typed_tag, false));
        if app.typed_found_nothing() {
            r = r.push(label("no results as typed", small(), t.ink_faint));
        }
    }

    let open = app
        .menu
        .as_ref()
        .is_some_and(|m| m.kind == MenuKind::Filter);
    let lit = open || folded;
    let words = match total {
        1 if folded => "1 filter".to_string(),
        n if folded => format!("{n} filters"),
        _ => "Filter".to_string(),
    };
    let filter = crate::bar::button(
        t,
        row![
            label(
                words,
                tk::sizes().caption,
                if lit { t.ink } else { t.ink_muted }
            )
            .font(if lit { SANS_SEMIBOLD } else { sans() }),
            icon(icons::chevron(t.ink_muted), crate::bar::mark())
        ]
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center),
        lit,
        Message::OpenMenu(MenuKind::Filter),
    );
    if app.lists_files() {
        r = r.push(tip(t, filter, "Filter  Ctrl F", tooltip::Position::Bottom));
    }
    // On a phone, before anything is typed, a way to Settings in sight from the start (the
    // Actions sheet holds it too), where the clear button stands once there are words.
    if crate::system::touch() && app.line.text.is_empty() && total == 0 {
        r = r.push(settings_button(app));
    }

    // The query is in the middle of its line, and the small line has the room above it, so that
    // neither moves as the other comes and goes. The query is over it: a finger's clear button
    // reaches up beside the small line.
    let query = container(r).center_y(Length::Fill).width(Length::Fill);
    let above = above.map(|line| {
        container(line)
            .height(READING_LINE)
            .align_y(Alignment::End)
            // In line with the query's words, past the glass.
            .padding(Padding::ZERO.left(tk::CONTROL + tk::SPACE_XS))
    });
    let lines = stack![or_empty(above.map(El::from)), query]
        .width(Length::Fill)
        .height(Length::Fill);
    container(lines)
        .height(query_height(app))
        .padding(Padding {
            top: 0.0,
            bottom: 0.0,
            left: EDGE,
            right: tk::SPACE_LG,
        })
        .width(Length::Fill)
        .into()
}

/// The button at the end of the empty query line on a phone that opens Settings.
fn settings_button(app: &App) -> El<'_> {
    let t = app.tokens;
    let gear = icons::glyph(appcore::menu::Glyph::Settings, t.ink_muted);
    icon_button(t, gear, Message::OpenSettings)
}

/// The query's clear button: a cross in a finger-sized target.
fn clear_words<'a>(t: Tokens) -> El<'a> {
    let cross = icons::cross(t.ink_muted);
    let clear = icon_button_of(t, cross, CLEAR_MARK, Message::ClearWords);
    let clear = crate::a11y::named(clear, Role::Button, "Clear the search");
    tip(
        t,
        clear,
        "Clear the search (Esc)",
        tooltip::Position::Bottom,
    )
}

/// The clear button's cross.
const CLEAR_MARK: f32 = 14.0;

/// The height of the small line above the query.
const READING_LINE: f32 = 22.0;

/// How much taller than `QUERY_LINE` the line is with room for that one.
const READING_ROOM: f32 = 16.0;

/// Whether the query line makes room for the small line above the query: always, so the
/// list does not jump as suggestions and the other reading come and go, but in a short
/// window (`App::short`), which needs the room for rows.
fn reading_room(app: &App) -> bool {
    !app.short()
}

/// The height of the query line, with the line above the query when it has room. It grows
/// with the person's text size; a short window's is a finger's target.
pub(crate) fn query_height(app: &App) -> f32 {
    if app.short() {
        return tk::sizes().target.max(tk::line(query_size()));
    }
    let grows =
        (tk::line(query_size()) - tk::line(tk::Sizes::of(crate::system::touch()).query)).max(0.0);
    tk::QUERY_LINE + grows + if reading_room(app) { READING_ROOM } else { 0.0 }
}

/// The query's text size.
fn query_size() -> f32 {
    tk::sizes().query
}

/// The room of the line under the query.
const UNDER_QUERY: f32 = 2.0;

/// A hairline under the query, or a thicker accent line while the index is being read. Both take
/// the same room, so that nothing under them moves as indexing begins and ends.
pub(crate) fn under_query(app: &App) -> El<'_> {
    let t = app.tokens;
    let reads = matches!(app.status, Status::Indexing(_) | Status::CatchingUp(_));
    let line = match reads {
        true => hline(t.spell, UNDER_QUERY),
        false => hline(t.divider, 1.0),
    };
    container(line)
        .height(UNDER_QUERY)
        .align_y(Alignment::End)
        .into()
}

/// Where the results start, from the window's top: under the header where it shows.
pub(crate) fn results_top(app: &App) -> f32 {
    let edge = if app.summon { SUMMON_EDGE } else { 0.0 };
    let header = if app.header_shows() {
        tk::sizes().header
    } else {
        0.0
    };
    edge + query_height(app) + UNDER_QUERY + header
}

/// The hairline around the summon window.
pub(crate) const SUMMON_EDGE: f32 = 1.0;

/// A layout's tag ("EN") in a small outlined box, tinted while `on`.
fn layout_tag<'a>(t: Tokens, tag: &str, on: bool) -> El<'a> {
    container(
        label(tag.to_string(), TAG, if on { t.spell } else { t.ink_muted }).font(SANS_SEMIBOLD),
    )
    .padding([0.0, tk::SPACE_XS])
    .style(styles::layout_tag(t, on))
    .into()
}

/// The text size of the small line above the query: smaller on a phone, where more suggestions fit for it.
fn small() -> f32 {
    match crate::system::touch() {
        true => 12.0,
        false => tk::CAPTION,
    }
}

/// The small line above the query, when there is something to say there: the suggestions, that
/// no filter is named as one being typed, or the query's reading on the other keyboard layout
/// (which one fills the list, and how many the other found). `offered` is `App::suggestions`.
fn reading_line(app: &App, offered: Option<(Offer, usize, bool)>) -> Option<El<'_>> {
    let t = app.tokens;
    if let Some((offer, at, cycling)) = offered {
        return Some(suggestion_line(t, offer, at, cycling));
    }
    if app.no_search() {
        return None;
    }
    // The names one may become are suggestions, while those are offered.
    if let Some((_, names)) = crate::filters::pending_names(&app.line.text) {
        let none = row![
            label("Filter", small(), t.ink_faint),
            label("no filter starts so", small(), t.ink_faint),
        ]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center);
        return names.is_empty().then(|| none.into());
    }
    let o = app.readings.other.as_ref()?;
    let (ink, note) = if app.readings.swapped {
        let n = app
            .shown_main_count
            .map(|n| format!("· showing {}", results_word(n)));
        (t.spell, n.unwrap_or_default())
    } else {
        let n = o.count.filter(|&n| n > 0)?;
        (t.ink_faint, format!("· {}", results_word(n)))
    };
    let line = row![
        layout_tag(t, &o.tag, app.readings.swapped),
        label(data::shown(&o.text).into_owned(), small(), ink).font(MONO),
        label(note, small(), t.ink_faint),
    ]
    .spacing(tk::SPACE_MD)
    .align_y(Alignment::Center);
    Some(
        button(line)
            .padding(0)
            .on_press(Message::SwapReading)
            .style(styles::bare)
            .into(),
    )
}

/// The suggestions above the query: where they come from, each choice (the one written in, or
/// that Tab would write, marked), and the keys that work on them now.
fn suggestion_line(t: Tokens, offer: Offer, at: usize, cycling: bool) -> El<'static> {
    let head = match offer.source {
        Source::Past => "Searched before",
        Source::Names => "Filter",
        Source::Values(name) => name,
    };
    let mut r = row![label(head, small(), t.ink_faint)]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center);
    let n = offer.choices.len();
    for (i, c) in offer.choices.into_iter().enumerate() {
        let on = i == at;
        let text = data::shown(&c.label).into_owned();
        let l = container(label(text, small(), if on { t.spell } else { t.ink_muted }).font(MONO))
            .padding([0.0, tk::SPACE_XS])
            .style(styles::choice(t, on));
        r = r.push(
            button(l)
                .padding(0)
                .on_press(Message::TakeChoice(i))
                .style(styles::bare),
        );
    }
    // Choices are tapped on a touch screen: the keys that cycle them mean nothing there.
    if !crate::system::touch() {
        if !cycling || n > 1 {
            r = r.push(kbd(t, "Tab"));
        }
        if cycling {
            if n > 1 {
                r = r.push(row![kbd(t, "Shift"), kbd(t, "Tab")].spacing(tk::SPACE_XXS));
            }
            r = r.push(kbd(t, "Esc"));
        }
    }
    r.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use iced::advanced::layout::Limits;
    use iced::advanced::widget::Tree;
    use iced::Size;
    use std::path::PathBuf;

    /// Whether the query field is focused in `tree`, laid out from `el`.
    fn query_focused(el: &mut El<'_>, tree: &mut Tree, id: &iced::widget::Id) -> bool {
        use iced::advanced::widget::operation::{self, Operation, Outcome};
        let r = renderer();
        let node =
            el.as_widget_mut()
                .layout(tree, &r, &Limits::new(Size::ZERO, Size::new(700.0, 1000.0)));
        let mut find = operation::focusable::find_focused();
        el.as_widget_mut().operate(
            tree,
            iced::advanced::Layout::new(&node),
            &r,
            &mut operation::black_box(&mut find),
        );
        matches!(find.finish(), Outcome::Some(f) if &f == id)
    }

    #[test]
    fn a_filter_token_added_before_the_field_keeps_its_focus() {
        use iced::advanced::widget::operation;
        // Tab or Right taking "ext:pdf " turns it into a token before the field. The token
        // took the field's place in the tree, and with it the field's state: focus was lost.
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 700.0;
        let id = app.query_id();
        let mut el = query_line(&app);
        let mut tree = Tree::new(el.as_widget());
        let r = renderer();
        let node = el.as_widget_mut().layout(
            &mut tree,
            &r,
            &Limits::new(Size::ZERO, Size::new(700.0, 1000.0)),
        );
        let mut focus = operation::focusable::focus::<()>(id.clone());
        el.as_widget_mut().operate(
            &mut tree,
            iced::advanced::Layout::new(&node),
            &r,
            &mut focus,
        );
        assert!(query_focused(&mut el, &mut tree, &id));
        drop(el);

        let _ = app.update(Message::QueryChanged("ext:pdf report".into()));
        assert_eq!(app.line.filters.len(), 1, "the filter became a token");
        let mut el = query_line(&app);
        tree.diff(el.as_widget());
        assert!(
            query_focused(&mut el, &mut tree, &id),
            "focus stays in the field"
        );

        // A folder scope's token too.
        drop(el);
        app.line.scope = Some(PathBuf::from("/home/ada/Documents"));
        let mut el = query_line(&app);
        tree.diff(el.as_widget());
        assert!(query_focused(&mut el, &mut tree, &id));
    }

    /// However many filters a phone's search has, and however large the text, the words typed keep
    /// room beside them, and the buttons after them stay whole.
    #[test]
    fn filters_leave_a_phone_room_for_the_words() {
        for (width, text) in [(360.0, 1.0), (411.0, 1.0), (411.0, 1.3), (360.0, 2.0)] {
            let mut app = touch_window(Default::default(), Size::new(width, 800.0), text);
            let mut told = Vec::new();
            for (k, typed) in ["ext:pdf ", "dm:7d ", "size:>100mb ", "type:code "]
                .into_iter()
                .enumerate()
            {
                let _ = app.update(Message::QueryChanged(format!("{typed}notes")));
                let n = app.line.filters.len();
                assert_eq!(n, k + 1, "{typed}");
                let line = query_line(&app);
                let line = lay(line, width);
                let c = cells(&cells(&line)[1]);
                let [_, input, clear, filter] = c else {
                    panic!("{n} filters: {c:?}")
                };
                let case = format!("{width}, {text}, {n} filters: {c:?}");
                assert!(input.size().width >= WORDS_LEAST, "{case}");
                assert_eq!(clear.size().width, tk::sizes().target, "{case}");
                let end = filter.bounds().x + filter.size().width;
                assert!(end <= width - tk::SPACE_LG - EDGE + 0.5, "{case}");
                let shown = placed_in(query_line(&app), Size::new(width, 100.0));
                told.push(shown.into_iter().map(|(s, _)| s).collect::<Vec<_>>());
            }
            assert_eq!(told.len(), 4);
            assert!(told[3].iter().any(|s| s == "4 filters"), "{told:?}");
            assert!(told[3].iter().all(|s| !s.starts_with('+')), "{told:?}");
        }
    }

    /// One short filter shows as itself on a phone, whose words then still have their room.
    #[test]
    fn a_phone_shows_one_short_filter() {
        let size = Size::new(360.0, 800.0);
        let mut app = touch_window(Default::default(), size, 1.0);
        let _ = app.update(Message::QueryChanged("ext:pdf notes".into()));
        let shown = placed_in(query_line(&app), size);
        assert!(shown.iter().any(|(s, _)| s == ".pdf"), "{shown:?}");
    }

    #[test]
    fn long_user_text_leaves_the_controls_their_room() {
        let long = "Projektunterlagen_Kunde_Mustermann_GmbH_2024-2026_final_überarbeitet_v3";
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 700.0;
        app.line.scope = Some(PathBuf::from(format!("/home/ada/{long}")));
        app.notice = Some(format!("Saved as @{long}{long}"));
        let line = lay(query_line(&app), 700.0);
        // The query's row: the layer under it, for the line above the query, is empty.
        let c = cells(&cells(&line)[1]);
        let (input, filter) = (&c[c.len() - 2], &c[c.len() - 1]);
        assert!(input.size().width > 200.0, "{:?}", input.size());
        assert!(filter.size().width > 40.0, "{:?}", filter.size());
        let foot = lay(footer(&app), 700.0);
        let actions = cells(&cells(&foot)[1]).last().unwrap().size().width;
        assert!(actions > 80.0, "{actions}");
    }

    /// Indexing begins and ends without moving what is under the query.
    #[test]
    fn the_line_under_the_query_keeps_its_room() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        for status in [
            Status::Idle,
            Status::Indexing(engine::Progress::listing(7, None)),
        ] {
            app.status = status;
            let line = crate::view::testing::lay(under_query(&app), 400.0);
            assert_eq!(line.size().height, UNDER_QUERY, "{:?}", app.status);
        }
    }
}
