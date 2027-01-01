//! Menus over the window: beside their button, at the pointer, or as a phone's sheet.

use super::*;
use crate::app::menus::{page_of, FOLD_KEY, PAGE_KEY};
use crate::bottom_sheet::BottomSheet;
use crate::{Anchor, Group, Menu, Page};
use iced::widget::column;
use iced::widget::{opaque, text_input};

/// The window with the open menu, if any, over it. Menus that open from the top of the
/// window open just under `top`, the height of the line they open from.
///
/// The window is the first layer of a stack whether or not a menu is open. iced matches
/// widgets to their state by their place in the tree: bare without a menu and a layer with
/// one, the window lost all of its state as a menu opened and again as it closed, so every
/// text in it was shaped anew and every scroll position went back to the top.
pub(crate) fn with_menu<'a>(app: &'a App, window: El<'a>, top: f32) -> El<'a> {
    // (A page Android's back gesture draws aside is an overlay too; no menu is open then.)
    let quiet = app.menu.is_some() && app.back.is_none();
    let page = stack![Element::new(Under {
        content: window,
        quiet
    })];
    let menu = match (&app.menu, &app.leaving) {
        // A sheet moves by itself, and dims the window as it does. One layer from the moment it
        // opens until it has left the window, also where another menu's takes its place.
        (Some(menu), _) if sheet(app, menu) => {
            let (entries, title) = (app.shown_entries(), sheet_title(app, menu));
            let content = menu_box(app, menu, entries, &title, app.tokens);
            let content = crate::a11y::modal(content, "Menu");
            let sheet = slides(app, content).back(app.sheet_back);
            return page.push(sheet).into();
        }
        (Some(menu), _) => menu,
        (None, Some(l)) => {
            let content = menu_box(app, &l.menu, l.entries.clone(), &l.title, app.tokens);
            return page.push(slides(app, content).open(false)).into();
        }
        (None, None) => return page.into(),
    };
    // Coming in: it fades and rises the last few pixels.
    let now = app.now;
    let p = if app.motion.menu.moving(now) {
        app.motion.menu.at(now)
    } else {
        1.0
    };
    let rise = (1.0 - p) * crate::motion::RISE;
    // A click outside the menu closes it, a right-click too.
    let scrim = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
        .on_press(Message::CloseMenu)
        .on_right_press(Message::CloseMenu);
    let entries = app.shown_entries();
    let (x, y, pad) = match (menu.kind, menu.anchor) {
        // A right-click's menu: at the pointer, or up and to the left of it near the
        // window's far edges. It only fades in; a rise would move it off the point. The
        // table's stay under the header, and so under the title they are about, as far to the
        // left as the window's edge pushes them; they scroll where the window is low.
        (_, Some(at)) => {
            let (w, h) = (menu_width(app, menu), point_menu_height(&entries, app));
            let to = if of_table(menu.kind) {
                let x = at.x.min(app.width - POINT_EDGE - w).max(0.0);
                Anchor { x, ..at }
            } else {
                appcore::menu::place(at, (w, h), (app.width, app.height), POINT_EDGE)
            };
            (
                Alignment::Start,
                Alignment::Start,
                Padding {
                    left: to.x,
                    top: to.y,
                    ..Padding::ZERO
                },
            )
        }
        (MenuKind::Item | MenuKind::Actions, None) => (
            Alignment::End,
            Alignment::End,
            Padding {
                right: tk::SPACE_LG,
                bottom: crate::bar::height(app) + tk::SPACE_MD + left_out(app, menu, &entries)
                    - rise,
                ..Padding::ZERO
            },
        ),
        // (The table's always have a point, above.)
        (MenuKind::Filter | MenuKind::Save | MenuKind::Columns | MenuKind::Title(_), None) => (
            Alignment::End,
            Alignment::Start,
            Padding {
                right: tk::SPACE_LG,
                top: top + tk::SPACE_XS + rise,
                ..Padding::ZERO
            },
        ),
        (MenuKind::Order | MenuKind::Status, None) => (
            Alignment::Start,
            Alignment::End,
            Padding {
                // Each opens over the control that opened it, edge to edge: the ring around
                // the box is outside it.
                left: if menu.kind == MenuKind::Order {
                    order_left(app)
                } else {
                    crate::bar::edge(app) - tk::SPACE_MD
                } - styles::RING,
                bottom: crate::bar::height(app) + tk::SPACE_MD - rise,
                ..Padding::ZERO
            },
        ),
    };
    let content = menu_box(app, menu, entries, "", app.tokens.faded(p));
    let placed = container(opaque(content))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(pad)
        .align_x(x)
        .align_y(y);
    let placed = crate::a11y::modal(placed, "Menu");
    page.push(scrim).push(placed).into()
}

/// `content` on a sheet at the window's bottom edge.
fn slides<'a>(app: &App, content: impl Into<El<'a>>) -> BottomSheet<'a, Message> {
    let (close, gone) = (Message::CloseMenu, Message::SheetGone);
    BottomSheet::new(content, app.tokens, close, gone).scale(app.scale.unwrap_or(1.0))
}

/// The window under a menu: while one is open (`quiet`), it opens nothing over itself. The
/// tooltip of the button the pointer pressed to open the menu would stay up, over the menu.
struct Under<'a> {
    content: El<'a>,
    quiet: bool,
}

impl iced::advanced::Widget<Message, iced::Theme, iced::Renderer> for Under<'_> {
    crate::wrap::passes!(
        same: tag, children, size, layout, operate, update, mouse_interaction, draw
    );

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &iced::Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        if self.quiet {
            return None;
        }
        self.content
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

/// The box of `menu` with its `entries`; `title` is a sheet's (`sheet_title`).
fn menu_box<'a>(
    app: &'a App,
    menu: &'a Menu,
    entries: Vec<crate::Entry>,
    title: &str,
    t: Tokens,
) -> El<'a> {
    let t = Tokens {
        hover: t.hover_overlay,
        ..t
    };
    let mut body = column![];
    let pointed = menu.anchor.is_some();
    let lined = menu_lined(menu);
    let sheet = sheet(app, menu);
    let touch = crate::system::touch();
    let s = tk::sizes();
    let width = menu_width(app, menu);
    // Inside the menu's ring, hairline and padding, on each side.
    let inside = width - 2.0 * MENU_FRAME;
    // The head's lead leaves the search field this much at least.
    const FIELD_MIN: f32 = 150.0;
    let lead_room = (inside - 2.0 * tk::SPACE_SM - tk::SPACE_MD - FIELD_MIN).max(0.0);

    if menu.kind == MenuKind::Status {
        // No field: what the app holds and is doing, then the speeds while a walk runs.
        if sheet {
            body = body.push(crate::touch::pull(sheet_grip(t)));
        }
        body = body.push(status_panel(app, t, inside, sheet));
        if !app.walking() {
            return menu_frame(t, body.padding(MENU_PAD), width, sheet);
        }
    } else if sheet && !asks(menu) {
        // It has no search field (a phone's keyboard would cover most of it): a grip, and its
        // title.
        let title_h = if title.is_empty() { 0.0 } else { SHEET_TITLE };
        // The line parts them from what has gone under them.
        let line = if menu.scroll > 0.0 {
            t.divider
        } else {
            Color::TRANSPARENT
        };
        body = body.push(
            column![
                sheet_grip(t),
                container(label(title.to_string(), s.body, t.ink).font(SANS_SEMIBOLD))
                    .height(title_h)
                    .padding([0.0, tk::SPACE_MD])
                    .align_y(Alignment::Center),
                hline(line, 1.0),
            ]
            .padding(Padding {
                bottom: tk::SPACE_XS,
                ..Padding::ZERO
            }),
        );
    } else if menu.kind != MenuKind::Order && !pointed {
        let (lead, hint) = match menu.kind {
            MenuKind::Actions => (String::new(), "Search actions"),
            MenuKind::Item => (app.menu_is_of().unwrap_or_default(), "Search actions"),
            MenuKind::Save => ("Save as".to_string(), "A name, then Enter"),
            _ => (String::new(), "Find a filter, or type one like dm:7d"),
        };
        // On a phone, as high as a finger and as large as what is typed over the list.
        let (field_h, size, small) = if sheet {
            (s.target, s.body, s.caption)
        } else {
            (MENU_FIELD, tk::BODY, tk::CAPTION)
        };
        let field = text_input(hint, &data::typed(&menu.query))
            .id(app.menu_query_id())
            .on_input(Message::MenuQuery)
            .size(size)
            .padding(0)
            .width(Length::Fill)
            .style(move |_, _| styles::bare_field(t));
        let field = crate::a11y::named(field, Role::TextInput, hint);
        let field = crate::touch::text_field(field);
        // The lead is always a cell, empty without one, so the field stays the second child
        // and keeps its focus when the selection (the lead) comes or goes.
        let lead: El = if lead.is_empty() {
            Space::new().into()
        } else {
            container(fit_label(t, &lead, lead_room, small, t.ink_muted))
                .max_width(lead_room + tk::SPACE_MD)
                .padding(Padding {
                    right: tk::SPACE_MD,
                    ..Padding::ZERO
                })
                .clip(true)
                .into()
        };
        let head = row![lead, field].align_y(Alignment::Center);
        if sheet {
            body = body.push(sheet_grip(t));
        }
        body = body.push(
            column![
                container(head)
                    .height(field_h)
                    .padding([0.0, if sheet { tk::SPACE_MD } else { tk::SPACE_SM }])
                    .align_y(Alignment::Center),
                hline(t.divider, 1.0),
            ]
            .padding(Padding {
                bottom: tk::SPACE_XS,
                ..Padding::ZERO
            }),
        );
    }

    if let Some(words) = menu_heading(menu).filter(|_| !sheet) {
        body = body.push(group_heading(t, words));
    }
    let head = body;
    let mut body = column![];
    if entries.is_empty() {
        body = body.push(
            container(label("Nothing matches", s.caption, t.ink_muted))
                .width(Length::Fill)
                .height(menu_group())
                .padding([0.0, tk::SPACE_MD])
                .align_y(Alignment::Center),
        );
    }
    let mut last_group = None;
    // `press` keeps the highlight on an entry; until then, the entries may have shrunk.
    let highlight = menu.at.min(entries.len().saturating_sub(1));
    // Entries that scroll leave the scrollbar its room.
    let last = entries.len().saturating_sub(1);
    let tall = entry_span(app, menu, &entries, last).1;
    let room = list_room(app, menu, title);
    let bar = if tall > room {
        MENU_BAR + tk::SPACE_XXS
    } else {
        0.0
    };
    body = body.padding(Padding::ZERO.right(bar));
    let keys_shown = !touch;
    // The picture before an entry, and the mark of the one in use: a dot, or on a touch screen
    // a tick that is seen at arm's length.
    let mark = if touch { TOUCH_MARK } else { tk::ICON };
    let gap = if touch { tk::SPACE_LG } else { MENU_GAP };
    let on_size = if touch { TOUCH_MARK } else { MENU_DOT };
    for (i, e) in entries.into_iter().enumerate() {
        if last_group != Some(e.group) {
            let (line, name) = over_group(lined, e.group, last_group.is_none());
            if line {
                body = body.push(
                    container(hline(t.divider, 1.0))
                        .height(MENU_SEP)
                        .padding([0.0, tk::SPACE_SM])
                        .align_y(Alignment::Center),
                );
            }
            if name {
                body = body.push(group_heading(t, e.group.title()));
            }
            last_group = Some(e.group);
        }
        // A finger picks what it taps: no entry is highlighted ahead of it, unless the arrows
        // moved the highlight.
        let at = i == highlight && (!touch || app.keyed);
        // What an arrow key does from the line, an arrow at its end does for a finger.
        let arrow = (touch && matches!(e.keys, PAGE_KEY | FOLD_KEY)).then(|| {
            let arrow = if e.keys == FOLD_KEY {
                icons::chevron
            } else {
                icons::chevron_right
            };
            container(icon(arrow(t.ink_muted), mark)).center_x(s.target)
        });
        // The name gives way to the keys and the dot: fitted, and clipped where the estimate
        // is short.
        let keys = if arrow.is_some() {
            s.target
        } else if e.keys.is_empty() || !keys_shown {
            0.0
        } else {
            e.keys.chars().count() as f32 * MONO_EM * tk::CAPTION + 2.0 * MENU_GAP
        };
        // Of the orders one is in use, as a phone's radio buttons say; the rest of that sheet's
        // lines have a box or a picture in the same place.
        let radio = touch && menu.kind == MenuKind::Order && e.tick.is_none() && e.glyph.is_none();
        let marked = e.on && !radio;
        let dot = if marked { on_size + gap } else { 0.0 };
        let ink = if at && !e.off { t.ink } else { t.ink_muted };
        let words = if e.off { t.ink_faint } else { t.ink };
        let lead = match (e.tick, e.glyph) {
            _ if radio => Some(icons::radio(e.on, if e.on { t.spell } else { t.ink_muted })),
            (Some(on), _) => {
                let ink = if on { t.spell } else { t.ink_muted };
                Some(icons::check_box(on, ink))
            }
            (None, glyph) => glyph.map(|g| icons::glyph(g, ink)),
        };
        let glyph = lead.as_ref().map_or(0.0, |_| mark + gap);
        let about = about_lines(&e, width);
        let inset = if about.is_empty() { 0.0 } else { tk::SPACE_MD };
        let name_room = inside - bar - 2.0 * (tk::SPACE_MD + inset) - keys - dot - glyph;
        let name_room = name_room.max(0.0);
        let whole = data::shown(&e.name);
        let name = fit_text(&whole, name_room, s.body);
        let cut = (name != whole).then(|| whole.into_owned().into());
        let note_room = (name_room - sans_width(&name, s.body) - gap).max(0.0);
        // A click on a ticked column unticks it, but for one from its arrow to the line's end:
        // that opens the column's page. A finger's arrow is a button beside the line, for a
        // screen reader too, which has no arrow keys there.
        let page = page_of(&e).filter(|_| e.tick.is_some() && (keys_shown || arrow.is_some()));
        let (arrow, beside) = match page.filter(|_| touch) {
            Some(page) => (None, arrow.map(|a| (a, page))),
            None => (arrow, None),
        };
        let edge = if arrow.is_some() || page.is_some() && !touch {
            0.0
        } else {
            tk::SPACE_MD
        };
        let mut line = row![].spacing(gap).align_y(Alignment::Center);
        line = line.extend(lead.map(|l| icon(l, mark)));
        let name = label(name, s.body, words).font(if e.on { SANS_SEMIBOLD } else { sans() });
        let name = container(name).max_width(name_room).clip(true);
        line = line.push(whole_over(t, name, cut));
        // A long note gives way to the name and keys: it ends in an ellipsis where it would
        // run into the name, and is clipped, never pushes, where the estimate is short.
        line = line.push(
            container(fit_label(
                t,
                &data::shown(&e.note),
                note_room,
                s.caption,
                t.ink_muted,
            ))
            .width(Length::Fill)
            .align_x(Alignment::End)
            .clip(true),
        );
        // No keyboard on a touch screen: an entry's keys are no help there.
        if keys_shown && !e.keys.is_empty() {
            line = line.push(match page {
                Some(page) => El::from(
                    button(mid(text(e.keys).size(tk::CAPTION).font(MONO)))
                        .height(Length::Fill)
                        .padding(Padding::ZERO.left(tk::SPACE_SM).right(tk::SPACE_MD))
                        .on_press(Message::MenuPage(page))
                        .style(styles::link(t)),
                ),
                None => mono(e.keys, t.ink_faint).into(),
            });
        }
        line = line.extend(arrow.map(El::from));
        if marked {
            let picture = if touch {
                icons::check(t.spell)
            } else {
                icons::dot(Dot::Live, t.spell)
            };
            line = line.push(icon(picture, on_size));
        }
        let entry = button(mid(line))
            .height(menu_entry())
            .width(Length::Fill)
            .padding(Padding::ZERO.left(tk::SPACE_MD).right(edge))
            .on_press_maybe((!e.off).then_some(Message::MenuRun(i)));
        // The dot is all that shows which choice is in use.
        let also = if e.on { "in use" } else { &e.about };
        let read = |line| crate::a11y::menu_line(line, e.tick, e.open, e.off, at, also);
        if about.is_empty() {
            let line = read(entry.flat_eased(t, tk::RADIUS_MD, at));
            body = body.push(match beside {
                Some((arrow, page)) => {
                    let more = button(mid(arrow))
                        .height(menu_entry())
                        .padding(0)
                        .on_press(Message::MenuPage(page))
                        .flat_eased(t, tk::RADIUS_MD, false);
                    let says = format!("{} options", e.name);
                    row![line, crate::a11y::named(more, Role::Button, says)].into()
                }
                None => line,
            });
            continue;
        }
        let entry = read(entry.style(styles::outlined(t, tk::RADIUS_MD, at)).into());
        let words = about.into_iter().map(|line| {
            let line = container(label(line, s.caption, t.ink_muted));
            El::from(line.height(tk::line(s.caption)))
        });
        let words = container(column(words)).padding(ABOUT_PAD);
        body = body.push(crate::a11y::unread(words));
        let sides = Padding::from([0.0, tk::SPACE_MD]);
        body = body.push(container(entry).padding(sides.bottom(ABOUT_END)));
    }
    // Entries taller than the window allows scroll inside the menu; the keyboard keeps the
    // highlighted one in view (`App::menu_into_view`).
    let list = scrollable(body)
        .id(app.menu_list_id())
        .direction(scrollable::Direction::Vertical(
            thin_bar(MENU_BAR).margin(1),
        ))
        .on_scroll(|v| Message::MenuScrolled(v.absolute_offset().y))
        .style(styles::scroll_over(t));
    let (list, head) = if !sheet {
        (crate::touch::pan(list), head)
    } else if menu.kind == MenuKind::Status {
        (crate::touch::pan_sheet(list), head)
    } else {
        // Its grip, title and field, pulled down, take the sheet along.
        let head = column![crate::touch::pull(head)];
        (crate::touch::pan_sheet(list), head)
    };
    let all = head.push(container(list).max_height(room));
    menu_frame(t, all.padding(MENU_PAD), width, sheet)
}

/// The box a menu's content sits in: raised over the window, or none on a sheet, which draws its
/// own.
fn menu_frame<'a>(t: Tokens, content: impl Into<El<'a>>, width: f32, sheet: bool) -> El<'a> {
    if sheet {
        return container(content).width(width).into();
    }
    raised(t, content, tk::RADIUS_LG).width(width).into()
}

/// The grip at the top of a sheet.
fn sheet_grip<'a>(t: Tokens) -> El<'a> {
    let grip = container(Space::new().width(GRIP_W).height(GRIP_H))
        .style(styles::bar(t.border_strong, GRIP_H / 2.0));
    container(grip)
        .center_x(Length::Fill)
        .center_y(SHEET_GRIP)
        .into()
}

/// Whether a hairline parts the groups of a menu's entries, as in the system's menus, and no
/// heading stands over each: at the pointer, the order, one short list, and the table's.
fn menu_lined(menu: &Menu) -> bool {
    menu.anchor.is_some() || menu.kind == MenuKind::Order || of_table(menu.kind)
}

/// What stands over the entries of `group` in a menu that is `lined` or not: a hairline, but over
/// the `first`, and the group's name, in a lined menu only where the entries do not say enough.
fn over_group(lined: bool, group: Group, first: bool) -> (bool, bool) {
    (lined && !first, !lined || group == Group::Height)
}

/// Whether the menu is one of the table's, which open under its header, or on a phone as a sheet.
fn of_table(kind: MenuKind) -> bool {
    matches!(kind, MenuKind::Columns | MenuKind::Title(_))
}

/// What stands over all the entries of a menu whose groups have no headings: the column, or the
/// page, that they are about.
fn menu_heading(menu: &Menu) -> Option<&'static str> {
    match (menu.kind, menu.page) {
        (MenuKind::Title(column), _) | (_, Some(Page::Title(column))) => Some(column.facts().title),
        (_, Some(Page::RowHeight)) => Some(Group::RowHeight.title()),
        (_, Some(Page::Index(_))) => Some(Group::NeedIndex.title()),
        _ => None,
    }
}

/// The title of a bottom sheet: the entry its actions are for, or what its lines are about; none
/// for the window's own actions.
pub(crate) fn sheet_title(app: &App, menu: &Menu) -> String {
    // Keys typed on a keyboard narrow the actions as in the searchable menu: the sheet shows
    // them in place of the title.
    if !menu.query.is_empty() {
        return format!("\u{201c}{}\u{201d}", data::shown(&menu.query));
    }
    if menu.kind == MenuKind::Order {
        return Group::Order.title().into();
    }
    if of_table(menu.kind) {
        return menu_heading(menu).unwrap_or(app.columns_title()).into();
    }
    let item = (menu.kind == MenuKind::Item).then(|| app.menu_is_of());
    let room = menu_width(app, menu) - 2.0 * (MENU_FRAME + tk::SPACE_MD);
    item.flatten()
        .map(|name| fit_text(&data::shown(&name), room, tk::sizes().body))
        .unwrap_or_default()
}

/// The heading over a group of entries, or over all of them.
fn group_heading(t: Tokens, words: &'static str) -> El<'static> {
    container(label(words, tk::sizes().caption, t.ink_faint))
        .height(menu_group())
        .padding(Padding {
            left: tk::SPACE_MD,
            right: tk::SPACE_MD,
            bottom: tk::SPACE_XS,
            ..Padding::ZERO
        })
        .align_y(Alignment::End)
        .into()
}

fn menu_width(app: &App, menu: &Menu) -> f32 {
    let touch = crate::system::touch();
    match menu.kind {
        _ if sheet(app, menu) => app.width.min(SHEET_MAX),
        MenuKind::Title(_) if !touch => 220.0,
        _ if menu.anchor.is_some() => POINT_W,
        MenuKind::Title(_) | MenuKind::Order => 220.0,
        MenuKind::Status => STATUS_W,
        MenuKind::Filter | MenuKind::Save => 400.0,
        MenuKind::Item | MenuKind::Actions | MenuKind::Columns => tk::MENU_W,
    }
}

/// A menu entry's height: on a touch screen, tall enough for a finger.
pub(crate) fn menu_entry() -> f32 {
    if crate::system::touch() {
        tk::sizes().row
    } else {
        30.0
    }
}

/// The words over an entry (`Entry::about`), in the lines they show in, in a menu `width` wide.
/// They leave the scrollbar its room whether it is there or not, which depends on how many lines
/// there are.
fn about_lines(e: &crate::Entry, width: f32) -> Vec<String> {
    let room = width - 2.0 * (MENU_FRAME + tk::SPACE_MD) - MENU_BAR - tk::SPACE_XXS;
    wrap_text(&data::shown(&e.about), room, tk::sizes().caption)
}

/// The padding around those words, and the room under the entry's own edge.
const ABOUT_PAD: Padding = Padding {
    top: tk::SPACE_XXS,
    right: tk::SPACE_MD,
    bottom: tk::SPACE_SM,
    left: tk::SPACE_MD,
};
const ABOUT_END: f32 = tk::SPACE_SM;

/// How high an entry is with the words over it.
fn entry_height(e: &crate::Entry, width: f32) -> f32 {
    let lines = about_lines(e, width).len();
    if lines == 0 {
        return menu_entry();
    }
    let words = lines as f32 * tk::line(tk::sizes().caption);
    ABOUT_PAD.top + words + ABOUT_PAD.bottom + menu_entry() + ABOUT_END
}

/// Whether `menu` shows as a bottom sheet: on a phone, every one that a button opens; on a tablet
/// the actions, as Android's overflow actions do, and the order. A long press's menu stays at the
/// finger, and a tablet's others at their button, columns under their header.
pub(crate) fn sheet(app: &App, menu: &Menu) -> bool {
    let kind = matches!(
        menu.kind,
        MenuKind::Item | MenuKind::Actions | MenuKind::Order
    ) || of_table(menu.kind);
    crate::system::touch() && menu.anchor.is_none() && (kind || app.phone())
}

/// Whether a menu asks for something typed, on a phone too: a filter, or the name to save one
/// under.
fn asks(menu: &Menu) -> bool {
    matches!(menu.kind, MenuKind::Filter | MenuKind::Save)
}

/// A bottom sheet: at most this wide (a tablet's), its grip and its title line.
const SHEET_MAX: f32 = 640.0;
const GRIP_W: f32 = 32.0;
const GRIP_H: f32 = 4.0;
pub(crate) const SHEET_GRIP: f32 = 20.0;
const SHEET_TITLE: f32 = 40.0;
const SHEET_HEAD: f32 = SHEET_GRIP + SHEET_TITLE + 1.0 + tk::SPACE_XS;
/// A group heading's height: 28, more by as much as its text is higher than one of 12 px.
pub(crate) fn menu_group() -> f32 {
    28.0 + (tk::line(tk::sizes().caption) - tk::line(tk::MEASURED_AT)).max(0.0)
}
/// The picture before an entry on a touch screen, and its tick on the one in use.
const TOUCH_MARK: f32 = 20.0;
/// The hairline between groups (`menu_lined`), with its room above and below.
const MENU_SEP: f32 = 9.0;
/// A right-click's menu: its width, and how near the window's edges it may open.
const POINT_W: f32 = 280.0;
const POINT_EDGE: f32 = tk::SPACE_SM;

/// How much lower a menu that opens upwards is for what is typed in its field, which leaves only
/// `entries`: it keeps its top, and so the field, where it opened.
fn left_out(app: &App, menu: &Menu, entries: &[crate::Entry]) -> f32 {
    if menu.query.is_empty() {
        return 0.0;
    }
    let room = list_room(app, menu, "");
    let high = |entries: &[crate::Entry]| entries_height(app, menu, entries).min(room);
    (high(&app.menu_entries(menu.kind)) - high(entries)).max(0.0)
}

/// How high the entries are, or the line that says that there are none.
fn entries_height(app: &App, menu: &Menu, entries: &[crate::Entry]) -> f32 {
    match entries.len() {
        0 => menu_group(),
        n => entry_span(app, menu, entries, n - 1).1,
    }
}

/// How tall a right-click's menu with these entries is, frame and all, before the window's
/// height limits it (`menu_list_room`).
fn point_menu_height(entries: &[crate::Entry], app: &App) -> f32 {
    let menu = app.menu.as_ref();
    let list = menu.map_or(0.0, |menu| entries_height(app, menu, entries));
    list.min(menu_list_room(app)) + 2.0 * MENU_FRAME + heading_height(app.menu.as_ref())
}

fn heading_height(menu: Option<&Menu>) -> f32 {
    menu.and_then(menu_heading).map_or(0.0, |_| menu_group())
}
/// The menu's padding inside its hairline, and all of its frame on one side: the ring, the
/// hairline and the padding.
const MENU_PAD: f32 = tk::SPACE_SM;
pub(crate) const MENU_FRAME: f32 = styles::RING + 1.0 + MENU_PAD;
/// The menu's search field's line.
const MENU_FIELD: f32 = 40.0;
/// The menu's search head: its field, the line under it and the gap after.
const MENU_HEAD: f32 = MENU_FIELD + 1.0 + tk::SPACE_XS;
/// Between an entry's name, note, keys and dot; the dot that marks the one in use.
const MENU_GAP: f32 = tk::SPACE_MD;
const MENU_DOT: f32 = 6.0;
/// The menu's scrollbar: thinner than the window's, the menu is small.
pub(crate) const MENU_BAR: f32 = 4.0;

/// How tall the open menu's entries may be before they scroll: the window's height less
/// what is above and below the menu, its head, padding and ring.
pub(crate) fn menu_list_room(app: &App) -> f32 {
    app.menu.as_ref().map_or(0.0, |menu| {
        let title = match sheet(app, menu) {
            true => sheet_title(app, menu),
            false => String::new(),
        };
        list_room(app, menu, &title)
    })
}

/// The same for `menu`, under `title` where it is a sheet.
fn list_room(app: &App, menu: &Menu, title: &str) -> f32 {
    let top = if app.settings_open && !app.summon {
        tk::QUERY_LINE
    } else {
        query_height(app)
    };
    if let Some(at) = menu.anchor {
        let above = if of_table(menu.kind) {
            at.y + heading_height(Some(menu))
        } else {
            POINT_EDGE
        };
        return (app.height - above - POINT_EDGE - 2.0 * MENU_FRAME).max(3.0 * menu_entry());
    }
    if sheet(app, menu) {
        // From the bottom edge up to the query line, which stays in sight above it.
        let title = if asks(menu) {
            tk::sizes().target
        } else if title.is_empty() {
            0.0
        } else {
            SHEET_TITLE
        };
        return (app.height - top - SHEET_HEAD + SHEET_TITLE - title - 2.0 * MENU_PAD)
            .max(3.0 * menu_entry());
    }
    let around = match menu.kind {
        // Over the footer, with a margin above.
        MenuKind::Item | MenuKind::Actions | MenuKind::Order | MenuKind::Status => {
            crate::bar::height(app) + tk::SPACE_MD + tk::SPACE_MD
        }
        // Under the query line, with a margin below.
        MenuKind::Filter | MenuKind::Save | MenuKind::Columns | MenuKind::Title(_) => {
            top + tk::SPACE_XS + tk::SPACE_MD
        }
    };
    let head = if menu.kind == MenuKind::Order {
        0.0
    } else {
        MENU_HEAD
    };
    // The frame, above and below.
    (app.height - around - head - 2.0 * MENU_FRAME).max(3.0 * menu_entry())
}

/// Where entry `at` sits in the open menu's scrolling entries, with the words over it: its top and
/// bottom, counting what stands over each group (`over_group`; what is over its own is kept in view
/// with it).
pub(crate) fn menu_entry_span(app: &App, entries: &[crate::Entry], at: usize) -> (f32, f32) {
    let menu = app.menu.as_ref();
    menu.map_or((0.0, 0.0), |menu| entry_span(app, menu, entries, at))
}

/// The same for `menu`.
fn entry_span(app: &App, menu: &Menu, entries: &[crate::Entry], at: usize) -> (f32, f32) {
    let (lined, width) = (menu_lined(menu), menu_width(app, menu));
    let mut y = 0.0;
    let mut last = None;
    for (i, e) in entries.iter().enumerate() {
        let top = y;
        if last != Some(e.group) {
            let (line, name) = over_group(lined, e.group, last.is_none());
            y += if line { MENU_SEP } else { 0.0 } + if name { menu_group() } else { 0.0 };
            last = Some(e.group);
        }
        if i == at {
            return (top, y + entry_height(e, width));
        }
        y += entry_height(e, width);
    }
    (0.0, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use appcore::columns::Table;
    use engine::Progress;
    use iced::advanced::layout::Node;
    use std::path::PathBuf;

    /// The order menu opens over its button: `order_left` agrees with the laid-out bar (within
    /// what the text estimate overshoots), in a
    /// wide and a narrow window, with and without a count and a chosen speed.
    #[test]
    fn the_order_menu_opens_over_its_button() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.line.text = "q".into();
        app.list
            .put(0, vec![item("report.pdf", "/home/ada", "q")], 1);
        for (width, count, reading) in [
            (1280.0, Some(7), false),
            (1280.0, Some(1_234_567), true),
            (1280.0, None, false),
            (720.0, Some(42), true),
        ] {
            app.width = width;
            app.counts = count.map(|all| engine::TypeCounts {
                all,
                ..Default::default()
            });
            app.status = if reading {
                Status::Indexing(Progress::listing(1_234_567, None))
            } else {
                Status::Ready {
                    unsaved: None,
                    entries: 99,
                }
            };
            // A desktop's bar, key hints and all, has room for everything.
            assert_eq!(
                footer_fit(&app),
                FooterFit {
                    usage: width > 800.0,
                    count_word: true,
                    other: true,
                    primary: true,
                    status_words: true,
                    count: true,
                    read: crate::view::footer::Read::Whole,
                    order: true,
                    settings: match width < 800.0 {
                        true => crate::view::footer::Settings::Gear,
                        false => crate::view::footer::Settings::Worded,
                    },
                },
                "{width} {count:?} {reading}"
            );
            let foot = lay(footer(&app), width);
            let lead = cells(&cells(&foot)[1]);
            let order = lead[1].bounds();
            // The cells are placed inside the bar's left padding.
            let at = order.x + crate::bar::edge(&app) - tk::SPACE_MD;
            let guess = order_left(&app);
            assert!(
                (guess - at).abs() <= 12.0,
                "{width} {count:?} {reading}: guessed {guess}, laid out at {at}"
            );
        }
    }

    /// A menu that opens upwards keeps the field in place as typing leaves fewer entries.
    #[test]
    fn the_menu_field_stays_where_it_is_typed_in() {
        for (width, height) in [(1280.0, 800.0), (900.0, 420.0)] {
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            (app.width, app.height) = (width, height);
            let _ = app.update(Message::OpenMenu(MenuKind::Actions));
            // Of the first words under the field: a heading, or that there is nothing, which
            // stands a little higher in its line.
            let top = |app: &App| {
                let made = with_menu(app, Space::new().into(), 0.0);
                let all = placed_in(made, iced::Size::new(width, height));
                all.first().expect("an entry").1.y
            };
            let whole = top(&app);
            for typed in ["c", "col", "nothing like it"] {
                let _ = app.update(Message::MenuQuery(typed.into()));
                let now = top(&app);
                assert!(
                    (now - whole).abs() < 3.0,
                    "{height} {typed}: {whole}, {now}"
                );
            }
        }
    }

    /// A click on a ticked column unticks it, but for one on the arrow at its end, as far as the
    /// line's edge: that opens the column's page, as the right arrow does.
    #[test]
    fn the_arrow_beside_a_column_opens_its_page() {
        use iced::mouse::{Button, Event};
        use iced::{Point, Size};
        let mut app = table_window(Default::default(), 720.0);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let (menu, size) = (app.menu.clone().unwrap(), Size::new(720.0, 460.0));
        let made = || menu_box(&app, &menu, app.shown_entries(), "", app.tokens);
        let texts = placed_in(made(), size);
        let of = |s: &str| texts.iter().find(|(words, _)| words == s).unwrap().1;
        let arrows: Vec<_> = texts.iter().filter(|(s, _)| s == "\u{2192}").collect();
        let line = of("Size");
        let arrow = arrows.iter().find(|(_, r)| (r.y - line.y).abs() < 6.0);
        let arrow = arrow.expect("an arrow on its line").1;
        // It stands under the arrow of Row height, which is no button of its own.
        assert!((arrow.x - arrows.last().unwrap().1.x).abs() < 0.1);
        let click = |x: f32| {
            let at = Point::new(x, line.center_y());
            let down = (Event::ButtonPressed(Button::Left), at);
            pointed(
                made(),
                size,
                &[down, (Event::ButtonReleased(Button::Left), at)],
            )
        };
        for x in [
            arrow.x - 4.0,
            arrow.center_x(),
            arrow.x + arrow.width + tk::SPACE_MD - 1.0,
        ] {
            let sent = click(x);
            let page = Page::Title(Column::Size);
            assert!(
                matches!(sent[..], [Message::MenuPage(p)] if p == page),
                "{x} {arrow:?} {sent:?}"
            );
        }
        for x in [line.x, arrow.x - 20.0] {
            let sent = click(x);
            assert!(
                matches!(sent[..], [Message::MenuRun(2)]),
                "{x} {line:?} {sent:?}"
            );
        }
    }

    /// The table's menus and their pages: all their lines show under the header where the window
    /// has the room, with every column there is in fewer than 420 px; in a lower one they scroll,
    /// in a box that ends above the window's edge.
    #[test]
    fn the_table_s_menus_fit_under_the_header() {
        let menus = [
            (MenuKind::Columns, None),
            (MenuKind::Columns, Some(Page::RowHeight)),
            (MenuKind::Columns, Some(Page::Title(Column::Size))),
            (MenuKind::Columns, Some(Page::Index(None))),
            // The one with the most said about it.
            (MenuKind::Columns, Some(Page::Index(Some(Column::Opened)))),
            (MenuKind::Title(Column::Size), None),
            (MenuKind::Title(Column::Name), None),
        ];
        for (summon, height) in [(false, 640.0), (true, 460.0), (false, 300.0)] {
            for (kind, page) in menus {
                let mut app = table_window(Default::default(), 720.0);
                (app.summon, app.height) = (summon, height);
                if matches!(page, Some(Page::Index(_))) {
                    app.set_kept(engine::AttrSet::EMPTY);
                }
                let _ = app.update(Message::OpenMenu(kind));
                if let Some(page) = page {
                    let _ = app.update(Message::MenuPage(page));
                }
                let (menu, entries) = (app.menu.clone().unwrap(), app.shown_entries());
                let made = format!("{kind:?}, {page:?} in {height}");
                let last = entries.len() - 1;
                let all = menu_entry_span(&app, &entries, last).1;
                let high = point_menu_height(&entries, &app);
                let laid = lay(menu_box(&app, &menu, entries, "", app.tokens), 720.0);
                // (The hairline is drawn on the padding, not beside it.)
                assert!((high - laid.size().height - 1.0).abs() <= 1.0, "{made}");
                let end = menu.anchor.unwrap().y + high;
                assert!(end <= height - POINT_EDGE, "{made}: to {end}");
                assert!(high < 420.0, "{made}: {high}");
                if height == 640.0 {
                    assert!(all <= menu_list_room(&app), "{made} scrolls");
                }
                // The keyboard reaches the last line.
                for _ in 0..=last {
                    let _ = app.update(Message::Key(crate::Press::Down));
                }
                let menu = app.menu.as_ref().unwrap();
                assert_eq!(menu.at, last, "{made}");
                assert!(menu.scroll + menu_list_room(&app) >= all, "{made}");
            }
        }
    }

    /// The sheets of a phone, and a tablet's: each line is as high as a finger needs, all of them
    /// show where there is room, and else they scroll under the query line, which stays in sight.
    #[test]
    fn a_touch_screen_s_sheets_have_lines_for_a_finger() {
        let sheets = [
            (MenuKind::Order, None),
            (MenuKind::Columns, None),
            (MenuKind::Columns, Some(Page::Title(Column::Folder))),
            (MenuKind::Columns, Some(Page::Index(Some(Column::Opened)))),
            (MenuKind::Filter, None),
            (MenuKind::Actions, None),
        ];
        for (text, width, height) in [
            (1.0, 390.0, 844.0),
            (1.0, 320.0, 560.0),
            (2.0, 360.0, 780.0),
            (1.0, 840.0, 400.0),
        ] {
            for (kind, page) in sheets {
                let size = iced::Size::new(width, height);
                let mut app = touch_window(Table::default(), size, text);
                if matches!(page, Some(Page::Index(_))) {
                    app.set_kept(engine::AttrSet::EMPTY);
                }
                let _ = app.update(Message::OpenMenu(kind));
                if let Some(page) = page {
                    let _ = app.update(Message::MenuPage(page));
                }
                let (menu, entries) = (app.menu.clone().unwrap(), app.shown_entries());
                let made = format!("{kind:?}, {page:?} in {size:?}, {text}");
                assert!(sheet(&app, &menu), "{made}");
                // The filters have a field in the title's place, the window's actions neither.
                let title_h = match kind {
                    MenuKind::Filter => tk::sizes().target,
                    MenuKind::Actions => 0.0,
                    _ => SHEET_TITLE,
                };
                let head = SHEET_HEAD - SHEET_TITLE + title_h;
                assert!(menu_entry() >= 48.0, "{made}");
                let room = menu_list_room(&app);
                let last = entries.len() - 1;
                let all = menu_entry_span(&app, &entries, last).1;
                let title = sheet_title(&app, &menu);
                let laid = lay(menu_box(&app, &menu, entries, &title, app.tokens), width);
                let high = laid.size().height;
                let list = head + 2.0 * MENU_PAD + all.min(room);
                assert!((high - list).abs() <= 1.0, "{made}: {high}, not {list}");
                assert!(high <= height - query_height(&app) + 1.0, "{made}: {high}");
                assert_eq!(laid.size().width, width.min(SHEET_MAX), "{made}");
                if height > 800.0 {
                    assert!(all <= room, "{made} scrolls");
                }
            }
        }
    }

    /// A phone's window with a sheet of `kind` over it, that has come in.
    fn with_sheet(kind: MenuKind) -> Live {
        let size = iced::Size::new(390.0, 844.0);
        let mut live = Live::new(touch_window(Table::default(), size, 1.0));
        live.frame();
        let _ = live.app.update(Message::OpenMenu(kind));
        live.settle();
        assert_eq!(live.sheet().unwrap().0, 0.0, "{kind:?}: in its place");
        live
    }

    /// How high the open menu's sheet is.
    fn sheet_height(app: &App) -> f32 {
        let menu = app.menu.clone().unwrap();
        let title = sheet_title(app, &menu);
        let box_ = menu_box(app, &menu, app.shown_entries(), &title, app.tokens);
        lay(box_, app.width).size().height
    }

    /// A finger that pulls a sheet down by its top takes it along, and puts it away where it lets
    /// go far enough down; from a little lower it comes back. The results behind it stay.
    #[test]
    fn a_sheet_follows_a_finger_from_its_top_and_nothing_behind_it_moves() {
        for kind in [MenuKind::Order, MenuKind::Filter, MenuKind::Status] {
            let mut live = with_sheet(kind);
            let high = sheet_height(&live.app);
            let top = live.app.height - high;
            assert!(top > query_height(&live.app), "{kind:?}: {top}");
            let grip = top + SHEET_GRIP / 2.0;
            let far = high * 0.6;
            for (by, goes) in [(high * 0.2, false), (far, true)] {
                let sent = live.drag(195.0, &[grip, grip + 11.0, grip + 11.0 + by]);
                assert!(sent.is_empty(), "{kind:?}: {sent:?}");
                let (at, _) = live.sheet().unwrap();
                assert!(
                    (at - by).abs() < 1.0,
                    "{kind:?}: {at} under a finger {by} down"
                );
                // Held still before it lifts: on a busy machine these moves are far enough apart
                // in time to have a speed, and a quick pull closes it from anywhere.
                std::thread::sleep(appcore::touch::FLING_STALE);
                let sent = live.lift();
                let closed = matches!(sent[..], [Message::CloseMenu]);
                assert_eq!(closed, goes, "{kind:?}: {sent:?}");
                assert_eq!(live.app.menu.is_none(), goes, "{kind:?}");
                live.settle();
                assert_eq!(live.sheet(), (!goes).then_some((0.0, 1.0)), "{kind:?}");
            }
        }
    }

    /// The list of a sheet scrolls under a finger, and once it is at its top a finger going down
    /// takes the sheet, in the same go. A line it went down on is not tapped.
    #[test]
    fn a_sheet_s_list_gives_the_finger_over_at_its_top() {
        let size = iced::Size::new(390.0, 460.0);
        let mut live = Live::new(touch_window(Table::default(), size, 1.0));
        let _ = live.app.update(Message::OpenMenu(MenuKind::Columns));
        live.settle();
        let scrolled = |live: &Live| live.app.menu.as_ref().map(|m| m.scroll);
        live.drag(195.0, &[400.0, 380.0, 300.0]);
        live.lift();
        live.settle();
        let down = scrolled(&live).unwrap();
        assert!(down > 50.0, "it scrolls: {down}");
        assert_eq!(live.sheet().unwrap().0, 0.0, "and the sheet stays");

        // Back up the list, and on past its top.
        let from = 200.0;
        live.drag(195.0, &[from, from + 20.0, from + down + 1.0]);
        assert_eq!(scrolled(&live), Some(0.0));
        assert_eq!(live.sheet().unwrap().0, 0.0);
        let sent = live.further(&[from + down + 5.0, from + down + 45.0]);
        assert!(sent.is_empty(), "{sent:?}");
        assert_eq!(live.sheet().unwrap().0, 40.0);
        // Held still, or a busy machine makes a quick pull of it, as above.
        std::thread::sleep(appcore::touch::FLING_STALE);
        let sent = live.lift();
        assert!(sent.is_empty(), "no line is tapped: {sent:?}");
        live.settle();
        assert_eq!(live.sheet(), Some((0.0, 1.0)));
        // To the side it is neither's.
        live.press_finger(100.0, 300.0);
        live.finger_to(160.0, 312.0);
        live.finger_to(260.0, 340.0);
        assert_eq!(live.sheet().unwrap().0, 0.0);
        assert!(live.lift().is_empty());
    }

    /// A short pull that ends fast flings it out; the system taking the finger does not.
    #[test]
    fn a_sheet_goes_when_flung_and_stays_when_the_finger_is_lost() {
        let mut live = with_sheet(MenuKind::Order);
        let grip = live.app.height - sheet_height(&live.app) + SHEET_GRIP / 2.0;
        let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
        live.press_finger(195.0, grip);
        for by in [15.0, 200.0] {
            pause();
            live.finger_to(195.0, grip + by);
        }
        assert!(live.lose_finger().is_empty());
        live.settle();
        assert_eq!(live.sheet(), Some((0.0, 1.0)));
        live.press_finger(195.0, grip);
        for by in [15.0, 45.0, 75.0] {
            pause();
            live.finger_to(195.0, grip + by);
        }
        assert!(matches!(live.lift()[..], [Message::CloseMenu]));
    }

    /// A finger held on the sheet, on a line too, is no right-click there: it still moves it.
    #[test]
    fn a_finger_held_still_can_still_pull_the_sheet() {
        for from_top in [SHEET_GRIP / 2.0, 100.0] {
            let mut live = with_sheet(MenuKind::Order);
            let y = live.app.height - sheet_height(&live.app) + from_top;
            live.press_finger(195.0, y);
            live.frames(40);
            assert!(live.app.menu.is_some());
            live.further(&[y + 20.0, y + 80.0]);
            assert_eq!(live.sheet().unwrap().0, 60.0, "{from_top}");
        }
    }

    /// A tap on a line of a sheet that is still coming in runs the line it went down on, however
    /// far that slides until the finger lifts, and trembles as a finger does.
    #[test]
    fn a_quick_tap_on_a_sheet_coming_in_counts() {
        let y = 844.0 - 60.0;
        for shown in [4, 7, 10, 13] {
            let size = iced::Size::new(390.0, 844.0);
            let mut live = Live::new(touch_window(Table::default(), size, 1.0));
            live.frame();
            let _ = live.app.update(Message::OpenMenu(MenuKind::Columns));
            live.frames(shown);
            let at = live.sheet().unwrap().0;
            assert!(at > 1.0, "{shown}: still on its way");
            live.press_finger(100.0, y);
            live.frames(3);
            assert!(live.sheet().unwrap().0 < at);
            live.finger_to(100.5, y);
            live.frames(3);
            let sent = live.lift();
            assert!(
                matches!(sent[..], [Message::MenuRun(_)]),
                "{shown}: {sent:?}"
            );
        }
    }

    /// A finger that rests on a sheet since it came in does not move where another one taps.
    #[test]
    fn a_second_finger_taps_what_is_under_it() {
        let size = iced::Size::new(390.0, 844.0);
        let mut live = Live::new(touch_window(Table::default(), size, 1.0));
        live.frame();
        let _ = live.app.update(Message::OpenMenu(MenuKind::Columns));
        let line = placed(&live.app, size);
        let line = line.iter().find(|(s, _)| s == "Type").unwrap().1.center_y();
        live.frames(7);
        live.press_finger(195.0, 840.0);
        live.frames(28);
        let sent = live.tap_beside(100.0, line);
        assert!(matches!(sent[..], [Message::MenuRun(3)]), "{sent:?}");
    }

    /// A closed menu's sheet slides out with the lines it had, over a window that is the
    /// person's again: a tap goes through it, nothing reads it, and nothing of the window's
    /// state is lost.
    #[test]
    fn a_closed_sheet_slides_out_over_a_window_that_works() {
        let mut live = with_sheet(MenuKind::Order);
        let page = live.states();
        // Beside it, a tap only closes it.
        let sent = live.tap(195.0, 100.0);
        assert!(matches!(sent[..], [Message::CloseMenu]), "{sent:?}");
        assert!(live.app.menu.is_none() && live.app.leaving.is_some());
        live.frame();
        let (at, shown) = live.sheet().unwrap();
        assert!(at > 0.0 && shown > 0.5, "on its way: {at} {shown}");
        assert!(live.app.leaving.as_ref().unwrap().entries.len() > 3);
        let read = placed(&live.app, iced::Size::new(390.0, 844.0));
        let title = |(s, _): &(String, _)| s == Group::Order.title();
        assert!(!read.iter().any(title), "{read:?}");
        // The bar under the sheet.
        let bar = live.app.height - 20.0;
        let sent = live.tap(live.app.width - 30.0, bar);
        assert!(
            matches!(sent[..], [Message::OpenMenu(MenuKind::Actions)]),
            "{sent:?}"
        );
        // The next menu's sheet goes on from where this one is.
        assert!(live.app.leaving.is_none());
        live.frame();
        assert!(live.sheet().unwrap().1 > 0.3, "{:?}", live.sheet());
        live.settle();
        let _ = live.app.update(Message::CloseMenu);
        live.settle();
        assert!(live.app.leaving.is_none() && live.sheet().is_none());
        assert_eq!(live.lost(&page[..1]), 0);
    }

    /// Back's gesture takes the sheet down a little, but not from a page of a menu, where Back
    /// goes to the menu's first entries; taken back, the sheet comes up again.
    #[test]
    fn a_sheet_gives_way_to_the_back_gesture() {
        use crate::backswipe::Back;
        let mut live = with_sheet(MenuKind::Columns);
        let moving = Message::BackSwipe(Back::Moving {
            progress: 0.5,
            from_left: true,
        });
        let _ = live.app.update(moving.clone());
        live.frame();
        let (at, _) = live.sheet().unwrap();
        assert!(at > 10.0 && at < 60.0, "{at}");
        live.settle();
        assert_eq!(live.sheet().unwrap().0, at, "it waits for the finger");
        let _ = live.app.update(Message::BackSwipe(Back::Cancelled));
        live.settle();
        assert_eq!(live.sheet(), Some((0.0, 1.0)));

        let page = Page::RowHeight;
        let _ = live.app.update(Message::MenuPage(page));
        live.settle();
        let _ = live.app.update(moving);
        live.frame();
        assert_eq!(live.sheet().unwrap().0, 0.0);
    }

    /// Another page with more or fewer lines: the sheet's top is where it was, and goes from
    /// there. A window of another size has it in its place at once.
    #[test]
    fn a_sheet_s_top_does_not_jump() {
        let mut live = with_sheet(MenuKind::Columns);
        let first = sheet_height(&live.app);
        let _ = live
            .app
            .update(Message::MenuPage(Page::Title(Column::Folder)));
        live.lay();
        let page = sheet_height(&live.app);
        assert_ne!(first, page);
        assert_eq!(live.sheet().unwrap().0, page - first);
        live.settle();
        assert_eq!(live.sheet().unwrap().0, 0.0);
        live.app.height = 600.0;
        live.lay();
        assert_eq!(live.sheet().unwrap().0, 0.0);
    }

    /// The counts of the status sheet show whole on the narrowest phone at the largest text.
    #[test]
    fn a_phone_s_status_shows_whole_counts_at_any_text_size() {
        for (text, width) in [(1.0, 360.0), (2.0, 360.0), (2.0, 411.0)] {
            let size = iced::Size::new(width, 800.0);
            let mut app = touch_window(Table::default(), size, text);
            app.engine = engine::Engine::new(vec![PathBuf::from("/storage/emulated/0")]);
            let _ = app.update(Message::OpenMenu(MenuKind::Status));
            app.live_details = true;
            count(&mut app, &[1_234_567]);
            let texts = placed(&app, size);
            let (_, at) = texts.iter().find(|(s, _)| s == "1,234,567").expect("it");
            assert!(at.x >= 0.0 && at.x + at.width <= width - 10.0, "{at:?}");
            let needs = 9.0 * MONO_EM * tk::sizes().caption;
            assert!(at.width >= needs - 1.0, "{text}: {at:?} for {needs}");
        }
    }

    /// A finger has no arrow keys: beside a ticked field is a button to its page, as high as the
    /// line and as wide as a finger, and the line itself ticks and unticks.
    #[test]
    fn the_arrow_beside_a_field_opens_its_page_for_a_finger() {
        let live = with_sheet(MenuKind::Columns);
        let size = iced::Size::new(live.app.width, live.app.height);
        let texts = placed(&live.app, size);
        let line = |name: &str| texts.iter().find(|(s, _)| s == name).unwrap().1.center_y();
        let tap = |x: f32, y: f32| with_sheet(MenuKind::Columns).tap(x, y);
        // Folder is ticked, Type is not: all of its line ticks it.
        let end = size.width - MENU_PAD;
        for y in [-23.0, 0.0, 23.0] {
            for x in [end - 47.0, end - 1.0] {
                let sent = tap(x, line("Folder") + y);
                assert!(
                    matches!(sent[..], [Message::MenuPage(Page::Title(Column::Folder))]),
                    "{x}, {y}: {sent:?}"
                );
            }
            for x in [MENU_PAD + 1.0, end - 49.0] {
                let sent = tap(x, line("Folder") + y);
                assert!(
                    matches!(sent[..], [Message::MenuRun(0)]),
                    "{x}, {y}: {sent:?}"
                );
            }
            let sent = tap(end - 5.0, line("Type") + y);
            assert!(matches!(sent[..], [Message::MenuRun(3)]), "{y}: {sent:?}");
        }
    }

    /// What a screen reader says of the sheets: which order is in use, what is ticked, the rows'
    /// height, and what the button beside a field is for.
    #[test]
    fn a_screen_reader_hears_the_state_of_a_sheet_s_lines() {
        use accesskit::Toggled;
        let size = iced::Size::new(390.0, 844.0);
        let mut app = touch_window(Table::default(), size, 1.0);
        let heard = |app: &App| -> Vec<(Role, String, Option<Toggled>)> {
            let tree = heard(app, size);
            let nodes = tree.nodes.into_iter().map(|(_, n)| n);
            nodes
                .filter_map(|n| Some((n.role(), n.label()?.to_string(), n.toggled())))
                .collect()
        };
        let _ = app.update(Message::OpenMenu(MenuKind::Order));
        let all = heard(&app);
        let has = |all: &[(Role, String, Option<Toggled>)], role, says: &str, on| {
            let found = all
                .iter()
                .any(|(r, s, t)| *r == role && s.starts_with(says) && *t == on);
            assert!(found, "{says:?} in {all:?}");
        };
        let (tick, plain) = (Role::MenuItemCheckBox, Role::MenuItem);
        has(&all, plain, "Newest, in use", None);
        has(&all, tick, "Reverse", Some(Toggled::False));
        has(&all, plain, "Fields\u{2026}", None);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let all = heard(&app);
        has(&all, tick, "Folder", Some(Toggled::True));
        has(&all, Role::Button, "Folder options", None);
        has(&all, tick, "Modified On the right", Some(Toggled::True));
        has(&all, tick, "Type", Some(Toggled::False));
        has(&all, plain, "Normal, in use", None);
        has(&all, plain, "Large", None);
        assert!(
            !all.iter().any(|(_, s, _)| s == "Type options"),
            "not ticked"
        );
    }

    /// Under the last title a menu reaches as far as the window's edge, not off to its left.
    #[test]
    fn a_title_s_menu_stays_under_it_near_the_window_s_edge() {
        let size = iced::Size::new(1000.0, 600.0);
        for x in [300.0_f32, 840.0, 995.0] {
            let mut app = table_window(Default::default(), size.width);
            let _ = app.update(Message::RightPress(iced::Point::new(x, 80.0)));
            let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
            let texts = placed(&app, size);
            let (_, words) = texts.iter().find(|(s, _)| s == "Largest first").unwrap();
            // The hairline is drawn on the frame, not beside it.
            let at = words.x - tk::SPACE_MD - MENU_FRAME + 1.0;
            let most = size.width - POINT_EDGE - 220.0;
            assert_eq!(at, x.min(most), "from {x}");
        }
    }

    /// A line that can be ticked says whether it is, one that does nothing now that it does
    /// not, and the button over the icons has a name.
    #[test]
    fn a_screen_reader_hears_the_state_of_a_menu_s_lines() {
        use accesskit::{Action, Toggled};
        let size = iced::Size::new(1000.0, 600.0);
        let mut app = table_window(Default::default(), size.width);
        let tree = heard(&app, size);
        let button = |(_, n): &&(_, accesskit::Node)| n.label() == Some("Columns");
        let (_, columns) = tree.nodes.iter().find(button).expect("the button");
        assert_eq!(columns.role(), Role::Button);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let tree = heard(&app, size);
        let line = |name: &str| {
            let named = |n: &accesskit::Node| n.label().is_some_and(|l| l.starts_with(name));
            let (_, n) = tree.nodes.iter().find(|(_, n)| named(n)).expect(name);
            (
                n.role(),
                n.toggled(),
                n.is_disabled(),
                n.supports_action(Action::Click),
            )
        };
        let (tick, plain) = (Role::MenuItemCheckBox, Role::MenuItem);
        assert_eq!(line("Size"), (tick, Some(Toggled::True), false, true));
        assert_eq!(line("Type"), (tick, Some(Toggled::False), false, true));
        assert_eq!(line("Row height"), (plain, None, false, true));
        assert_eq!(line("Reset table"), (plain, None, true, false));

        // What is said over a line is read with it, as one: the line has the highlight.
        app.set_kept(engine::AttrSet::EMPTY);
        let _ = app.update(Message::MenuPage(Page::Index(Some(Column::Marks))));
        for _ in 0..6 {
            let _ = app.update(Message::Key(crate::Press::Down));
        }
        let tree = heard(&app, size);
        let said = |words: &str| -> Vec<&accesskit::Node> {
            let has = |s: Option<&str>| s.is_some_and(|s| s.contains(words));
            let nodes = tree.nodes.iter().map(|(_, n)| n);
            nodes.filter(|n| has(n.label()) || has(n.value())).collect()
        };
        assert_eq!(said("Marks")[0].is_expanded(), Some(true));
        assert_eq!(said("Created")[0].is_expanded(), Some(false));
        let asks = said("one new pass");
        assert_eq!(asks.len(), 1);
        let words = asks[0].label().unwrap();
        assert!(words.starts_with("Index it and show, Filter and sort by marks"));
        assert_eq!((asks[0].role(), asks[0].is_selected()), (plain, Some(true)));
        assert!(
            said("hidden, read-only").len() == 1,
            "and not again where it is"
        );
    }

    /// The tooltip of what the pointer rests on, a menu's button say, goes while a menu is
    /// open: it would lie over it.
    #[test]
    fn no_tooltip_shows_over_a_menu() {
        use iced::advanced::{layout::Limits, widget::Tree, Layout, Shell};
        use iced::{mouse, Event, Point, Rectangle, Size};
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        (app.width, app.height) = (400.0, 400.0);
        let r = renderer();
        let all = Rectangle::with_size(Size::new(400.0, 400.0));
        let mut tree = Tree::empty();
        for (open, shows) in [(false, true), (true, false), (false, true)] {
            let _ = if open {
                app.update(Message::OpenMenu(MenuKind::Order))
            } else {
                app.update(Message::CloseMenu)
            };
            let over = Space::new().width(100).height(20);
            let tip = tooltip(over, "Filter", tooltip::Position::Bottom);
            let mut el = with_menu(&app, tip.delay(std::time::Duration::ZERO).into(), 0.0);
            tree.diff(el.as_widget());
            let limits = Limits::new(Size::ZERO, all.size());
            let node = el.as_widget_mut().layout(&mut tree, &r, &limits);
            let at = Point::new(10.0, 10.0);
            el.as_widget_mut().update(
                &mut tree,
                &Event::Mouse(mouse::Event::CursorMoved { position: at }),
                Layout::new(&node),
                mouse::Cursor::Available(at),
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut Vec::new()),
                &all,
            );
            let over =
                el.as_widget_mut()
                    .overlay(&mut tree, Layout::new(&node), &r, &all, Vector::ZERO);
            assert_eq!(over.is_some(), shows, "a menu open: {open}");
        }
    }

    /// Beside its preview pane, under it, on a phone's page and in Settings: whatever is under
    /// a menu keeps its state. (The disk space window: `space::tests`.)
    #[test]
    fn what_is_under_a_menu_keeps_its_state() {
        for (page, width) in [
            ("beside", 1300.0),
            ("under", 800.0),
            ("phone", 400.0),
            ("settings", 1300.0),
        ] {
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            (app.width, app.height) = (width, 700.0);
            app.preview = Some(true);
            app.page = page == "phone";
            app.settings_open = page == "settings";
            app.line.text = "q".into();
            app.list.height = 500.0;
            let rows = (0..8).map(|i| item(&format!("q{i}.txt"), "/home/ada", "q"));
            app.list.put(0, rows.collect(), 8);
            menus_keep_the_state(&mut app, page);
        }
    }

    /// The bottom bar while a walk runs: the status is a chip, a chosen speed shows on it, and
    /// the speed menu lays out above it.
    #[test]
    fn the_speed_chip_and_menu_lay_out() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 700.0;
        app.status = Status::Indexing(Progress::listing(1_234_567, None));
        let plain = lay(footer(&app), 700.0);
        app.engine.set_speed(engine::Speed::Background);
        let chosen = lay(footer(&app), 700.0);
        let first = |n: &Node| cells(&cells(n)[1])[0].size().width;
        assert!(first(&chosen) > first(&plain), "the speed's name shows");
        let _ = app.update(Message::OpenMenu(MenuKind::Status));
        let menu = app.menu.clone().unwrap();
        let laid = lay(
            menu_box(&app, &menu, app.shown_entries(), "", app.tokens),
            700.0,
        );
        assert!(laid.size().width >= 300.0, "{:?}", laid.size());
        app.engine.set_speed(engine::Speed::Auto);
    }

    /// A picture of the window with the speed menu open, for a look. Run:
    /// `SHOT=/tmp/speed.ppm cargo test -p dizzy-ui --lib -- --ignored speed_menu_shot`.
    #[test]
    #[ignore]
    fn speed_menu_shot() {
        let (width, height) = (900.0f32, 760.0f32);
        let mut app = App::blank(engine::Engine::new(vec![PathBuf::from("/home/ada")]));
        app.width = width;
        app.height = height;
        let progress = engine::Progress::listing(1_234_567, None);
        app.status = Status::Indexing(progress);
        let before = std::time::Instant::now() - std::time::Duration::from_secs(5);
        let mut clock = crate::pace::Clock::default();
        clock.see(before, engine::Progress::listing(782_567, None));
        app.walk_clock = Some(clock);
        if std::env::var("SHOT_DARK").is_ok() {
            app.tokens = crate::tokens::DARK;
        }
        let _ = app.update(Message::OpenMenu(MenuKind::Status));
        // What a NAS walk might look like, for the panel.
        if let Some(p) = &mut app.status_panel {
            let ms = std::time::Duration::from_millis;
            let now = std::time::Instant::now();
            p.overview.walk = Some(engine::WalkNow {
                took: ms(60_000),
                threads: 8,
                most: 64,
                workers: 24,
                listing: 22,
                waiting: 900,
                remote: true,
                spinning: false,
                low_priority: false,
                held_back: false,
                flight: Some(engine::FlightNow {
                    in_flight: 24,
                    limit: 24,
                    peak: 32,
                    base: Some(ms(12)),
                    last: Some(ms(48)),
                    down: None,
                }),
            });
            p.overview.shares = vec![
                engine::ShareNow {
                    path: PathBuf::from("/mnt/backup"),
                    offline: true,
                    ..Default::default()
                },
                engine::ShareNow {
                    path: PathBuf::from("/mnt/media"),
                    rescanned: Some(now),
                    full: Some(1_764_000_000),
                    every: Some(std::time::Duration::from_secs(3 * 86_400)),
                    ..Default::default()
                },
            ];
            let fail = |path: &str, kind, next_try| engine::FolderFailure {
                path: PathBuf::from(path),
                kind,
                error: "Permission denied (os error 13)".into(),
                at: std::time::SystemTime::now(),
                attempts: 1,
                next_try,
            };
            p.overview.failed = engine::FailedFolders {
                folders: vec![
                    fail(
                        "/mnt/media/@Recycle",
                        engine::FailureKind::NoPermission,
                        None,
                    ),
                    fail(
                        "/mnt/media/Photos/2019/an album with a rather long name/raw",
                        engine::FailureKind::ReadError,
                        Some(now + std::time::Duration::from_secs(600)),
                    ),
                ],
                not_kept: 0,
            };
            p.overview.storage.packed = true;
            p.overview.storage.names_compressed = true;
            p.overview.memory = Some(412 << 20);
        }
        count(&mut app, &[1_204_551, 2_412_880, 9_301_774]);
        app.usage = Some(crate::usage::Usage {
            ram: Some(640 << 20),
            disk: Some(1100 << 20),
            cpu: Some(18.0),
        });
        // SHOT_READY: the panel once the walk is over.
        if std::env::var("SHOT_READY").is_ok() {
            app.status = Status::Ready {
                entries: 12_919_205,
                unsaved: None,
            };
            app.follow_walk();
        }
        shot(&mut app, width, height, "/tmp/speed-menu.ppm");
    }
}
