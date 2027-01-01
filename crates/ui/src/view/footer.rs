//! The bottom bar, which leaves out what its width has no room for.

use super::*;
use appcore::menu::Glyph;

/// What the bottom bar of the search window shows, where it cannot show everything (large
/// text on a phone or a small tablet): it leaves out, in this order, the app's own use, the word
/// beside the gear of Settings, the word after the
/// count, what else is done with the entry a phone's preview shows, the primary action (a tap on
/// the row does it), the status's words and a chosen speed (its dot stays, and its panel says
/// them), all but the numbers of what is read inside files, the count, and those numbers. Opening
/// the entry a phone's preview shows goes late, then the order, and the gear last. Actions,
/// which holds everything else, always shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FooterFit {
    pub(super) usage: bool,
    pub(super) count_word: bool,
    pub(super) other: bool,
    pub(super) primary: bool,
    pub(super) status_words: bool,
    pub(super) count: bool,
    pub(super) read: Read,
    pub(super) order: bool,
    pub(super) settings: Settings,
}

/// How the bar shows the button that opens Settings (`bar::settings`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Settings {
    Worded,
    Gear,
    Gone,
}

/// How the bar says how far a search inside files got (`read_so_far`, `read_in_short`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Read {
    Whole,
    Short,
    Gone,
}

impl Read {
    fn words(self, p: &engine::ContentProgress) -> Option<String> {
        match self {
            Read::Whole => read_so_far(p),
            Read::Short => read_in_short(p),
            Read::Gone => None,
        }
    }
}

/// The widths `footer_fit_of` and `order_left` add up, from the same text widths the rows use.
struct FooterParts {
    /// The app's own use, where the window shows it (`usage::shows`).
    usage: Option<f32>,
    /// The status chip's words: what is indexed and its state (`bar::words`).
    said: String,
    /// The status chip, without and with its words (and a chosen speed).
    status: f32,
    status_words: f32,
    /// The count, without and with its word; none on the first view.
    count: Option<(f32, f32)>,
    /// The files known to hold the words, the button that stops a search inside files, and what a
    /// slow first screen says of its progress.
    progress: Vec<f32>,
    /// What a search inside files says of its progress, whole and in short.
    read: Option<(f32, f32)>,
    order: f32,
    /// The primary action, its key hint and the rule after it, or the first of `Ways`.
    primary: Option<f32>,
    /// The second of `Ways`.
    other: Option<f32>,
    /// Actions and its key hint.
    actions: f32,
}

impl FooterParts {
    fn read_width(&self, how: Read) -> Option<f32> {
        let (whole, short) = self.read?;
        match how {
            Read::Whole => Some(whole),
            Read::Short => Some(short).filter(|w| *w > 0.0),
            Read::Gone => None,
        }
    }
}

fn footer_parts(app: &App) -> FooterParts {
    use crate::bar;
    let c = bar::text();
    let button = 2.0 * tk::SPACE_MD;
    let (_, _, state, _) = bar::state(app);
    let status = button + 2.0 * bar::mark() + tk::SPACE_SM;
    let said = bar::words(app, state);
    let mut status_words = status + tk::SPACE_SM + sans_width(&said, c);
    let speed = app.engine.speed();
    if bar::walking(app) && speed != engine::Speed::Auto {
        status_words += tk::SPACE_SM + sans_width(speed.label(), c) * 1.05;
    }
    let count = result_count(app).map(|n| {
        let digits = group(n).chars().count() as f32 * MONO_EM * c;
        let word = if n == 1 { "result" } else { "results" };
        (digits, digits + tk::SPACE_XS + sans_width(word, c))
    });
    let mut progress = Vec::new();
    if let Some(words) = inside_count(app) {
        progress.push(button + sans_width(&words, c));
    }
    let read = app.reading_said().and_then(|p| {
        let wide = |how: Read| how.words(&p).map_or(0.0, |words| sans_width(&words, c));
        read_so_far(&p).map(|_| (wide(Read::Whole), wide(Read::Short)))
    });
    if app.reads_on() {
        progress.push(button + sans_width("Stop", c));
    }
    if let Some(p) = slow_start(app) {
        progress.push(sans_width(&format!("searching… {}%", p / 10), c));
    }
    let order = button + sans_width(app.order.label(), c) + tk::SPACE_XS + bar::mark();
    // A key hint beside a button's word, where the bar shows them (`footer_keys`).
    let hint = |keys: &str| {
        if footer_keys(app) {
            tk::SPACE_SM + kbd_width(keys)
        } else {
            0.0
        }
    };
    let ways = Ways::of(app);
    let primary = footer_primary(app)
        .map(|word| button + sans_width(word, c) * 1.05 + hint("Enter") + footer_gap(app) + 1.0)
        .or(ways.as_ref().map(Ways::open_width));
    let other = ways.map(|w| w.other_width(true));
    let actions = button + sans_width("Actions", c) + hint("Ctrl K");
    FooterParts {
        usage: crate::usage::width(app),
        said,
        status,
        status_words,
        count,
        progress,
        read,
        order,
        primary,
        other,
        actions,
    }
}

/// How far a slow first screen (the tiny profile reading from disk) is, in thousandths. A search
/// inside files says that otherwise.
fn slow_start(app: &App) -> Option<u32> {
    let run = &app.run;
    run.searching
        .filter(|_| run.reading.is_none() && app.waiting())
}

/// How many results the bottom bar counts. None with nothing typed, which lists saved filters
/// and recent files, nor for a search that cannot be read.
pub(crate) fn result_count(app: &App) -> Option<u64> {
    if app.asks_pages().is_some() {
        return (!app.waiting()).then_some(app.list.total as u64);
    }
    let counts = app.counts.as_ref()?;
    // The run's own type: one typed in the query ("type:image") is no token.
    let run = app.run.handle.as_ref().and_then(|h| h.query().file_type);
    let ty = run.or_else(|| app.file_type());
    let n = ty.map_or(counts.all, |ty| counts.get(ty));
    (!app.home() && app.run.error.is_none()).then_some(n)
}

/// The files known to hold the words, beside the names counted, where there is room to say it.
fn inside_count(app: &App) -> Option<String> {
    let n = app.list.inside_total() as u64;
    let shows = app.list.has_inside() && !app.home() && app.run.error.is_none();
    (shows && app.width >= FOOTER_INSIDE_FROM).then(|| format!("{} inside files", group(n)))
}

/// The space between the bottom bar's parts.
fn footer_gap(app: &App) -> f32 {
    if app.narrow() {
        tk::SPACE_MD
    } else {
        tk::SPACE_LG
    }
}

/// Whether the bottom bar shows its key hints: where keys are what the person uses, in a
/// window wide enough for them (`FOOTER_KEYS_FROM`).
fn footer_keys(app: &App) -> bool {
    !crate::system::touch() && app.width >= FOOTER_KEYS_FROM
}

/// The bottom bar's primary action, if it has one: Use a saved filter, Open an entry, or look
/// inside files where that line is selected.
/// On a touch screen a tap on the entry opens it: a bottom-bar Open would act on a
/// selection nobody can see.
fn footer_primary(app: &App) -> Option<&'static str> {
    match app.home_line().filter(|_| app.home()) {
        _ if crate::system::touch() => None,
        _ if app.on_lead() => Some(match app.command() {
            Some(_) => "Run",
            None => "Copy",
        }),
        Some(Home::Saved(_)) => Some("Use"),
        Some(Home::Opened(_)) => Some("Open"),
        None if app.on_offer() => Some("Search inside"),
        None => app.selected_item().map(|_| "Open"),
    }
}

/// `footer_fit_of`, measuring the parts itself.
#[cfg(test)]
pub(crate) fn footer_fit(app: &App) -> FooterFit {
    footer_fit_of(app, &footer_parts(app))
}

/// What the bottom bar shows (`FooterFit`), at any width, from its parts' widths: as much as
/// leaves Actions whole. The note between the lead and the end takes only the room left
/// over, so it does not count.
fn footer_fit_of(app: &App, p: &FooterParts) -> FooterFit {
    let gap = footer_gap(app);
    // The bar's padding: from the edge to the status, and after Actions.
    let frame = crate::bar::edge(app) - tk::SPACE_MD + tk::SPACE_MD;
    let width = |f: FooterFit| -> f32 {
        let mut parts = vec![
            if f.status_words {
                p.status_words
            } else {
                p.status
            },
            p.actions,
        ];
        parts.extend(p.usage.filter(|_| f.usage));
        parts.extend(f.order.then_some(p.order));
        let (gear, worded) = crate::bar::settings_width();
        match f.settings {
            Settings::Worded => parts.push(worded),
            Settings::Gear => parts.push(gear),
            Settings::Gone => {}
        }
        if let Some((bare, worded)) = p.count.filter(|_| f.count) {
            parts.push(if f.count_word { worded } else { bare });
        }
        if f.primary {
            parts.extend(p.primary);
        }
        if f.other {
            parts.extend(p.other);
        }
        parts.extend(p.progress.iter().copied());
        parts.extend(p.read_width(f.read));
        // A gap on each side of the note, or of the space that stands for it.
        frame + parts.iter().sum::<f32>() + gap * parts.len() as f32
    };
    let mut fit = FooterFit {
        usage: true,
        count_word: app.width >= FOOTER_WORDS_FROM,
        other: true,
        primary: true,
        status_words: true,
        count: true,
        read: Read::Whole,
        order: app.lists_files(),
        // A phone has its gear in the query line.
        settings: match app.phone() {
            true => Settings::Gone,
            false => Settings::Worded,
        },
    };
    for step in 0..12 {
        if width(fit) <= app.width {
            break;
        }
        match step {
            0 => fit.usage = false,
            1 if fit.settings == Settings::Worded => fit.settings = Settings::Gear,
            1 => {}
            2 => fit.count_word = false,
            3 => fit.other = false,
            4 => fit.primary = app.entry_bar(),
            5 => fit.status_words = false,
            6 => fit.read = Read::Short,
            7 => fit.count = false,
            8 => fit.read = Read::Gone,
            9 => fit.primary = false,
            10 => fit.order = false,
            _ => fit.settings = Settings::Gone,
        }
    }
    fit
}

/// Where the bottom bar's order button starts, from the window's left edge, so its menu
/// opens over it. An estimate from the same text widths the rows use; the test
/// `the_order_menu_opens_over_its_button` holds it to the laid-out bar.
pub(crate) fn order_left(app: &App) -> f32 {
    let p = footer_parts(app);
    let status = match footer_fit_of(app, &p).status_words {
        true => p.status_words,
        false => p.status,
    };
    crate::bar::edge(app) - tk::SPACE_MD + status + footer_gap(app)
}
/// The bottom bar shows its key hints from this width: under it, a phone's 360 to 430
/// points, the status, count, order and the two actions fill the bar without them, or as
/// many of them as fit (`footer_fit_of`).
const FOOTER_KEYS_FROM: f32 = 520.0;
/// From this width the bar says how many files hold the words.
const FOOTER_INSIDE_FROM: f32 = 620.0;
/// Under this width, 360 points on a phone, the count goes without "results".
const FOOTER_WORDS_FROM: f32 = 360.0;

/// What was just done, or what went wrong, in the bar; it fades in, and out before it goes.
pub(crate) fn notice(app: &App, room: f32) -> Option<El<'_>> {
    let t = app.tokens;
    let said = app.notice.as_ref().filter(|_| !app.phone())?;
    let fade = &app.motion.notice;
    let ink = if fade.moving(app.now) {
        Color {
            a: fade.at(app.now),
            ..t.ink
        }
    } else {
        t.ink
    };
    let size = crate::bar::text();
    Some(fit_label(t, &data::shown(said), room, size, ink))
}

/// The search window's bottom bar (the summon window's too): the status, the results, the
/// order, a note, and the actions. See `bar` for what every screen's bar shares.
pub(crate) fn footer(app: &App) -> El<'_> {
    use crate::bar;
    let ways = Ways::of(app);
    if let Some(ways) = ways.as_ref().filter(|_| app.paged()) {
        return entry_bar(app, ways);
    }
    let t = app.tokens;
    let c = bar::text();
    // Measured once: they name the roots, which the engine hands out under a lock.
    let parts = footer_parts(app);
    let fit = footer_fit_of(app, &parts);
    let mut lead = vec![bar::status_with(
        app,
        fit.status_words.then_some(parts.said),
    )];
    // Before what changes with each key typed, so that it stays where it is.
    let order_open = app.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Order);
    if fit.order {
        lead.push(crate::bar::button(
            t,
            row![
                label(app.order.label(), c, t.ink_muted),
                icon(icons::chevron(t.ink_muted), crate::bar::mark())
            ]
            .spacing(tk::SPACE_XS)
            .align_y(Alignment::Center),
            order_open,
            Message::OpenMenu(MenuKind::Order),
        ));
    }
    if let Some(n) = result_count(app).filter(|_| fit.count) {
        // The narrowest phones, or large text on one, keep the number alone.
        let word = fit
            .count_word
            .then(|| label(if n == 1 { "result" } else { "results" }, c, t.ink_muted));
        lead.push(
            row![mono(group(n), t.ink).size(c)]
                .extend(word.map(El::from))
                .spacing(tk::SPACE_XS)
                .align_y(Alignment::Center)
                .into(),
        );
    }
    if let Some(words) = inside_count(app) {
        lead.push(crate::bar::button(
            t,
            label(words, c, t.ink_muted),
            false,
            Message::ShowKnown,
        ));
    }
    // A search inside files can be stopped, and says how far its reading got. The button is
    // first: the words change as it reads.
    if app.reads_on() {
        lead.push(crate::bar::button(
            t,
            label("Stop", c, t.ink),
            false,
            Message::StopReading,
        ));
    }
    if let Some(p) = app.reading_said() {
        lead.extend(fit.read.words(&p).map(|w| label(w, c, t.ink_muted).into()));
    }
    if let Some(p) = slow_start(app) {
        lead.push(label(format!("searching… {}%", p / 10), c, t.ink_muted).into());
    }
    // A refused query says which word and why, without covering the results, in at most
    // `cap`, and the bar cuts it to the room the buttons after it leave.
    let cap = (app.width * 0.4).max(120.0);
    let note = if let Some(e) = &app.run.error {
        let quoted = sans_width("\u{201c}\u{201d}: ", c);
        let word_room = (cap - quoted - sans_width(e.reason, c)).max(48.0);
        let whole = data::shown(&e.word);
        let word = fit_text(&whole, word_room, c);
        let said = |word: &str| format!("\u{201c}{word}\u{201d}: {}", e.reason);
        let cut = (word != whole).then(|| said(&whole).into());
        // A filter still being typed is no mistake yet: what it takes is a hint.
        let ink = if app.line.completes(&e.word) {
            t.ink_muted
        } else {
            t.danger
        };
        Some(whole_over(t, bar::note(said(&word), ink), cut))
    } else if let Some(said) = notice(app, cap) {
        Some(said)
    } else if app.summon {
        // The summon window keeps its bar to the count and the keys.
        None
    } else {
        // Why the selected top hit is one, in words.
        app.why_line()
            .map(|why| fit_label(t, &why, cap, c, t.ink_muted))
    };

    // Two key hints stay on screen: the primary action, and the menu of what the window does.
    // A window too narrow for them, a phone's, keeps the words and drops the keys.
    let hint = |keys| key_hint(t, keys).filter(|_| footer_keys(app));
    let mut end = Vec::new();
    if let Some(primary) = footer_primary(app).filter(|_| fit.primary) {
        end.push(crate::bar::button(
            t,
            row![label(primary, c, t.ink).font(SANS_SEMIBOLD)]
                .extend(hint("Enter"))
                .spacing(tk::SPACE_SM)
                .align_y(Alignment::Center),
            false,
            Message::Open,
        ));
        end.push(bar::rule(app));
    }
    if let Some(ways) = &ways {
        end.extend(fit.primary.then(|| ways.open(t)));
        end.extend(fit.other.then(|| ways.other(t, true)));
    }
    match fit.settings {
        Settings::Gone => {}
        shown => end.push(bar::settings(app, shown == Settings::Worded)),
    }
    end.push(actions(app, hint("Ctrl K")));
    bar::bar(app, lead, note, end, fit.usage)
}

/// The button of the menu of what the window does, with its key.
fn actions<'a>(app: &App, key: Option<El<'a>>) -> El<'a> {
    let t = app.tokens;
    let open = app
        .menu
        .as_ref()
        .is_some_and(|m| m.kind == MenuKind::Actions && m.anchor.is_none());
    crate::bar::button(
        t,
        row![label("Actions", crate::bar::text(), t.ink)]
            .extend(key)
            .spacing(tk::SPACE_SM)
            .align_y(Alignment::Center),
        open,
        Message::OpenMenu(MenuKind::Actions),
    )
}

/// A message over the foot of a phone's list or preview, whole and in as many lines as it takes:
/// the bar has room for a word or two of it. It goes at a tap, or by itself where it is one that
/// does (`App::flash`). Not while another app waits for a file, whose line says it (`pick_banner`).
pub(crate) fn message(app: &App) -> Option<El<'_>> {
    let words = app.notice.as_ref().filter(|_| app.phone())?;
    if app.pick.is_some() {
        return None;
    }
    let fade = &app.motion.notice;
    let t = match fade.moving(app.now) {
        true => app.tokens.faded(fade.at(app.now)),
        false => app.tokens,
    };
    let s = tk::sizes();
    let words = text(data::shown(words).into_owned())
        .size(s.caption)
        .font(sans())
        .color(t.ink)
        .wrapping(Wrapping::WordOrGlyph)
        .width(Length::Fill);
    let card = button(
        row![words, icon(icons::cross(t.ink_muted), tk::SPACE_LG)]
            .spacing(tk::SPACE_LG)
            .align_y(Alignment::Center),
    )
    .padding([tk::SPACE_LG, tk::SPACE_XL])
    .on_press(Message::NoticeGone(app.notice_seq))
    .style(styles::bare);
    Some(
        container(raised(t, card, tk::RADIUS_LG))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(tk::SPACE_MD)
            .align_y(Alignment::End)
            .into(),
    )
}

/// What the bar does with the entry a phone's preview shows (`App::entry_bar`), at the thumb
/// whatever the preview holds: open it, and share it or show its place.
struct Ways {
    open: &'static str,
    other: (&'static str, Message),
    glyph: Glyph,
}

impl Ways {
    fn of(app: &App) -> Option<Self> {
        let item = app.selected_item().filter(|_| app.entry_bar())?;
        let (other, glyph) = if shares(item) {
            (SHARE, Glyph::Share)
        } else {
            (SHOW_IN_FOLDER, Glyph::Folder)
        };
        Some(Ways {
            open: open_word(app, item),
            other,
            glyph,
        })
    }

    fn open<'a>(&self, t: Tokens) -> El<'a> {
        let c = crate::bar::text();
        let open = button(mid(label(self.open, c, t.on_spell).font(SANS_SEMIBOLD)))
            // It has an edge, which the bar's own does not touch.
            .height(crate::bar::control() - tk::SPACE_MD)
            .padding([0.0, tk::SPACE_XL])
            .on_press(Message::Open)
            .primary_eased(t, tk::RADIUS_SM);
        // The bar takes its first part for a button with no edge of its own, and brings it out by
        // its padding: this one has an edge.
        container(open)
            .padding(Padding::ZERO.left(tk::SPACE_MD))
            .into()
    }

    fn open_width(&self) -> f32 {
        words_width(self.open) + 2.0 * tk::SPACE_XL + tk::SPACE_MD
    }

    /// With its picture, or as a word alone.
    fn other<'a>(&self, t: Tokens, picture: bool) -> El<'a> {
        let (words, msg) = self.other.clone();
        let picture = picture.then(|| icon(icons::glyph(self.glyph, t.ink_muted), tk::ICON));
        let words = row![]
            .push(picture)
            .push(label(words, crate::bar::text(), t.ink))
            .spacing(tk::SPACE_XS)
            .align_y(Alignment::Center);
        crate::bar::button(t, words, false, msg)
    }

    fn other_width(&self, picture: bool) -> f32 {
        let picture = if picture {
            tk::ICON + tk::SPACE_XS
        } else {
            0.0
        };
        words_width(self.other.0) + picture + 2.0 * tk::SPACE_MD
    }
}

/// How wide a button's words are in the bar. (Semibold, they are a little wider than `sans_width`
/// says.)
fn words_width(words: &str) -> f32 {
    sans_width(words, crate::bar::text()) * 1.05
}

/// The bar under a phone's page (`App::paged`): it is about the entry alone. The second way goes
/// without its picture and then goes, where large text leaves it no room: the entry's menu, under
/// More, has it too.
fn entry_bar<'a>(app: &'a App, ways: &Ways) -> El<'a> {
    let t = app.tokens;
    let more = words_width(MORE) + 2.0 * tk::SPACE_MD;
    let rest = crate::bar::edge(app) + ways.open_width() + more + 3.0 * tk::SPACE_MD;
    let fits = |picture| rest + ways.other_width(picture) <= app.width;
    let other = fits(false).then(|| ways.other(t, fits(true)));
    let lead = std::iter::once(ways.open(t)).chain(other).collect();
    let open = app.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Item);
    let words = label(MORE, crate::bar::text(), t.ink);
    let more = crate::bar::button(t, words, open, Message::OpenMenu(MenuKind::Item));
    crate::bar::bar(app, lead, None, vec![more], true)
}

/// The button of the entry's menu under a phone's page.
const MORE: &str = "More";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use engine::Progress;
    use iced::advanced::layout::Limits;
    use iced::advanced::widget::Tree;
    use iced::Size;
    use std::path::PathBuf;

    /// In the summon window's width, a long notice beside a walk's speed chip is cut to the
    /// room left: Open and Actions stay whole, inside the window.
    #[test]
    fn a_long_note_leaves_the_bar_its_actions() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.summon = true;
        app.width = crate::shell::SUMMON.width;
        app.status = Status::Indexing(Progress::listing(1_234_567, None));
        app.engine.set_speed(engine::Speed::Background);
        app.counts = Some(engine::TypeCounts {
            all: 1_234,
            ..Default::default()
        });
        app.line.text = "q".into();
        app.list
            .put(0, vec![item("report.pdf", "/home/ada", "q")], 1);
        app.notice = Some("Saved as @reports in Documents and Work folders".into());
        // The note gives up its room: the bar keeps everything else.
        assert_eq!(
            footer_fit(&app),
            FooterFit {
                usage: false,
                count_word: true,
                other: true,
                primary: true,
                status_words: true,
                count: true,
                read: Read::Whole,
                order: true,
                settings: Settings::Gear,
            }
        );
        let foot = lay(footer(&app), app.width);
        let actions = cells(&cells(&foot)[1]).last().unwrap().bounds();
        assert!(actions.width > 80.0, "{actions:?}");
        assert!(actions.x + actions.width <= app.width, "{actions:?}");
        app.engine.set_speed(engine::Speed::Auto);
    }

    /// A click on the bar's Settings opens it from the full window at any width a desktop's has,
    /// by its gear where there is no room for its word, and "Back to search" leaves it. A phone has
    /// its gear in the query line instead.
    #[test]
    fn settings_has_a_button_of_its_own_and_a_way_back() {
        for (width, worded) in [(1280.0, true), (480.0, false)] {
            let mut app = App::blank(engine::Engine::new(Vec::new()));
            (app.width, app.height) = (width, 700.0);
            app.line.text = "q".into();
            app.list
                .put(0, vec![item("report.pdf", "/home/ada", "q")], 1);
            app.counts = Some(engine::TypeCounts {
                all: 1_234,
                ..Default::default()
            });
            let size = Size::new(width, 700.0);
            let find = |app: &App, what: &str| {
                let all = placed(app, size);
                all.into_iter().find(|(s, _)| s == what).map(|(_, at)| at)
            };
            assert_eq!(find(&app, "Settings").is_some(), worded, "{width}");
            // Just before Actions, whose words start a button's padding in.
            let actions = find(&app, "Actions").unwrap();
            let x = actions.x - tk::SPACE_MD - footer_gap(&app) - tk::SPACE_MD - 4.0;
            let mut live = Live::new(app);
            live.press(x, actions.center_y());
            live.release();
            assert!(live.app.settings_open, "{width}");
            let back = find(&live.app, "Back to search").unwrap();
            assert!(back.x < 60.0, "{width}: {back:?}");
            live.press(back.center_x(), back.center_y());
            live.release();
            assert!(!live.app.settings_open, "{width}");
        }
        let phone = touch_window(Default::default(), Size::new(411.0, 860.0), 1.0);
        assert_eq!(footer_fit(&phone).settings, Settings::Gone);
        let tablet = touch_window(Default::default(), Size::new(1200.0, 800.0), 1.0);
        assert_eq!(footer_fit(&tablet).settings, Settings::Worded);
    }

    /// The app's own use gives way before anything else: at no width does it push Actions out.
    #[test]
    fn the_apps_own_use_leaves_the_buttons_their_room() {
        let mut app = App::blank(engine::Engine::new(vec!["/home/ada".into()]));
        app.show_usage = true;
        app.usage = Some(crate::usage::Usage {
            ram: Some(142 << 20),
            disk: Some(88 << 20),
            cpu: Some(3.2),
        });
        app.line.text = "q".into();
        app.list
            .put(0, vec![item("report.pdf", "/home/ada", "q")], 1);
        app.counts = Some(engine::TypeCounts {
            all: 1_234,
            ..Default::default()
        });
        for (width, usage) in [(900.0, false), (1100.0, true), (1280.0, true)] {
            app.width = width;
            let foot = lay(footer(&app), width);
            let actions = cells(&cells(&foot)[1]).last().unwrap().bounds();
            assert!(actions.width > 100.0, "{width}: {actions:?}");
            assert!(actions.x + actions.width <= width, "{width}: {actions:?}");
            let fit = footer_fit(&app);
            assert_eq!(fit.usage, usage, "{width}");
            assert_eq!(fit.settings, Settings::Worded, "{width}");
        }
    }

    /// What comes and goes as a query is typed, and as files are read, moves no button: the count
    /// and how far the reading is come after them.
    #[test]
    fn the_bars_buttons_stay_in_place_as_results_come() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 1280.0;
        app.line.text = "q".into();
        let at = |app: &App, what: &str| {
            let foot = placed_in(footer(app), Size::new(app.width, 40.0));
            foot.iter().find(|(s, _)| s == what).map(|(_, at)| at.x)
        };
        let order = at(&app, "Newest");
        assert!(order.is_some());
        let mut reading = engine::ContentProgress {
            candidates: 1_200,
            ..Default::default()
        };
        for all in [7, 1_234_567] {
            app.counts = Some(engine::TypeCounts {
                all,
                ..Default::default()
            });
            (app.run.reading, app.run.reads_long) = (None, false);
            assert_eq!(at(&app, "Newest"), order, "{all}");
            // A reading that has just begun offers no stop: most end at once.
            app.run.reading = Some(reading);
            assert_eq!(at(&app, "Stop"), None);
            app.run.reads_long = true;
            let stop = at(&app, "Stop");
            assert!(stop.is_some());
            reading.listed = true;
            reading.read = 900;
            app.run.reading = Some(reading);
            assert_eq!((at(&app, "Newest"), at(&app, "Stop")), (order, stop));
        }
    }

    /// The next search inside files, a key later, leaves the words of the one before until it is
    /// done or takes long.
    #[test]
    fn what_was_read_stays_in_the_bar_while_the_next_search_begins() {
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        let done = engine::ContentProgress {
            done: true,
            read: 40,
            ..Default::default()
        };
        app.run.read_before = Some(done);
        app.run.reading = Some(engine::ContentProgress::default());
        assert_eq!(app.reading_said(), Some(done));
        app.run.reads_long = true;
        assert_eq!(app.reading_said(), app.run.reading);
        app.run.reading = None;
        assert_eq!(app.reading_said(), None, "not a search inside files");
    }

    /// With text at twice its size on a phone, the bottom bar lets go of what it can do without,
    /// in the order `FooterFit` says, until Actions fits whole; the order menu still opens over
    /// its button.
    #[test]
    fn large_text_keeps_actions_in_a_phones_bar() {
        crate::system::set_touch_for_test(true);
        let roots = vec![
            PathBuf::from("/home/ada/Documents"),
            PathBuf::from("/media/ada/Photo archive"),
        ];
        let mut app = App::blank(engine::Engine::new(roots));
        app.line.text = "q".into();
        app.list
            .put(0, vec![item("report.pdf", "/home/ada", "q")], 1);
        // A phone, the narrowest, and a foldable's or small tablet's inner screen, which is
        // wide enough for key hints but shows none on a touch screen.
        let windows = [
            (1.0, 411.0),
            (1.3, 411.0),
            (2.0, 411.0),
            (2.0, 360.0),
            (2.0, 600.0),
            (2.0, 840.0),
        ];
        // A quiet bar, and a busy one: a walk at a chosen speed, a long count, a long search
        // inside files.
        for busy in [false, true] {
            app.counts = Some(engine::TypeCounts {
                all: if busy { 1_234_567 } else { 1_234 },
                ..Default::default()
            });
            app.status = if busy {
                Status::Indexing(Progress::listing(1_234_567, None))
            } else {
                Status::Ready {
                    unsaved: None,
                    entries: 99,
                }
            };
            app.run.reading = busy.then(|| engine::ContentProgress {
                listed: true,
                candidates: 54_321,
                read: 12_345,
                unread: 67,
                ..Default::default()
            });
            app.run.reads_long = busy;
            app.engine.set_speed(if busy {
                engine::Speed::Background
            } else {
                engine::Speed::Auto
            });
            for (scale, width) in windows {
                crate::system::set_text_scale_for_test(scale);
                app.width = width;
                let foot = lay(footer(&app), width);
                let bar = cells(&cells(&foot)[1]);
                let actions = bar.last().unwrap().bounds();
                let label = sans_width("Actions", tk::sizes().caption);
                let at = format!("{busy} {scale} {width}");
                assert!(actions.width >= label, "{at}: {actions:?}");
                assert!(
                    actions.x + actions.width <= width - tk::SPACE_MD + 0.5,
                    "{at}: {actions:?}"
                );
                // The button is as tall as its words.
                assert!(
                    actions.height >= tk::line(tk::sizes().caption),
                    "{at}: {actions:?}"
                );
                // After the status.
                let laid = bar[1].bounds().x + crate::bar::edge(&app) - tk::SPACE_MD;
                assert!(
                    !footer_fit(&app).order || (order_left(&app) - laid).abs() <= 12.0,
                    "{at}: guessed {}, laid out at {laid}",
                    order_left(&app)
                );
            }
        }
        app.engine.set_speed(engine::Speed::Auto);
        // At the default size a phone's quiet bar keeps everything but the key hints.
        app.run.reading = None;
        app.counts = Some(engine::TypeCounts {
            all: 1_234,
            ..Default::default()
        });
        app.status = Status::Ready {
            unsaved: None,
            entries: 99,
        };
        crate::system::set_text_scale_for_test(1.0);
        app.width = 411.0;
        assert!(footer_fit(&app).primary && footer_fit(&app).status_words);
        crate::system::set_touch_for_test(false);
    }

    /// The bottom bar's buttons are a finger's target tall on a touch screen, or more where their
    /// words are, and the bar as tall as they are; a desktop's keeps its design.
    #[test]
    fn the_bar_is_as_tall_as_a_finger_or_its_text_needs() {
        crate::system::set_touch_for_test(true);
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        app.width = 411.0;
        app.height = 800.0;
        app.line.text = "q".into();
        app.list
            .put(0, vec![item("report.pdf", "/home/ada", "q")], 1);
        assert!(!app.short());
        for scale in [1.0, 2.0] {
            crate::system::set_text_scale_for_test(scale);
            let caption = tk::sizes().caption;
            let target = tk::sizes().target;
            assert!(target >= 48.0);
            assert_eq!(crate::bar::height(&app), target + 1.0, "{scale}");
            // The bar's buttons hold their words, and so does the query line's Filter.
            let foot = lay(footer(&app), 411.0);
            let actions = cells(&cells(&foot)[1]).last().unwrap().bounds();
            assert!(actions.height >= tk::line(caption), "{scale}: {actions:?}");
            assert_eq!(actions.height, target, "{scale}");
            let line = lay(query_line(&app), 411.0);
            let filter = cells(&cells(&line)[1]).last().unwrap().bounds();
            assert!(filter.height >= tk::line(caption), "{scale}: {filter:?}");
        }
        crate::system::set_text_scale_for_test(1.0);
        crate::system::set_touch_for_test(false);
        // A desktop's bar and buttons keep their design size.
        assert_eq!(crate::bar::height(&app), tk::FOOTER);
        app.width = 900.0;
        let foot = lay(footer(&app), 900.0);
        let actions = cells(&cells(&foot)[1]).last().unwrap().bounds();
        assert_eq!(actions.height, tk::CONTROL);
    }

    /// A phone's bar opens the entry its preview shows and has its menu whole at any text size,
    /// and what comes between where there is room. Under a page the status and the order, about
    /// nothing in sight, are gone; beside a list they stay, with a way to stop what is being read.
    /// They are back with the list, and always there on a tablet.
    #[test]
    fn a_phone_s_preview_has_its_entry_s_bar() {
        for (width, height, text) in [
            (411.0, 860.0, 1.0),
            (360.0, 780.0, 1.0),
            (360.0, 780.0, 2.0),
            (860.0, 411.0, 1.0),
            (700.0, 411.0, 2.0),
        ] {
            let case = format!("{width}, {text}");
            let mut app = touch_window(Default::default(), Size::new(width, height), text);
            app.preview = Some(!app.paged());
            app.page = app.paged();
            app.run.reading = Some(engine::ContentProgress {
                candidates: 1_200,
                read: 300,
                ..Default::default()
            });
            app.run.reads_long = true;
            assert!(app.entry_bar(), "{case}");
            let foot = placed_in(footer(&app), Size::new(width, height));
            let has = |what: &str| foot.iter().any(|(s, _)| s == what);
            // A page is of the entry alone; beside a list the bar is the window's.
            let menu = if app.paged() { "More" } else { "Actions" };
            assert!(has("Open") && has(menu), "{case}: {foot:?}");
            assert_eq!(has("Show in folder"), text == 1.0, "{case}: {foot:?}");
            for list_s in ["Newest", "Stop"] {
                assert_eq!(has(list_s), !app.paged(), "{case}: {foot:?}");
            }
            let mut end = 0.0;
            for (word, at) in &foot {
                let natural = sans_width(word, crate::bar::text());
                assert!(at.x >= end && at.width >= natural * 0.9, "{case}: {foot:?}");
                end = at.x + at.width;
            }
            assert!(end <= width, "{case}: {foot:?}");
            // With the list back, so is its bar.
            (app.preview, app.page) = (Some(false), false);
            app.run.reading = None;
            assert!(!app.entry_bar());
            let foot = placed_in(footer(&app), Size::new(width, height));
            assert!(foot.iter().any(|(s, _)| s == "Newest"), "{case}: {foot:?}");
            assert!(foot.iter().all(|(s, _)| s != "Open"), "{case}: {foot:?}");
        }
        let mut tablet = touch_window(Default::default(), Size::new(1200.0, 800.0), 1.0);
        tablet.preview = Some(true);
        assert!(!tablet.entry_bar());
    }

    /// A phone's bar has no room for more than a word or two of a message, so it stands over the
    /// bar whole, and goes at a tap. On a tablet it is in the bar.
    #[test]
    fn a_message_shows_whole_on_a_phone() {
        let said = "Could not open report.pdf: no app on this phone opens files of its kind";
        for (width, height, text) in [(411.0, 860.0, 1.0), (360.0, 780.0, 2.0)] {
            let size = Size::new(width, height);
            let mut app = touch_window(Default::default(), size, text);
            app.notice = Some(said.into());
            let shown = placed(&app, size);
            let at = shown
                .iter()
                .find(|(s, _)| s == said)
                .expect("the message")
                .1;
            let bar = height - crate::bar::height(&app);
            assert!(at.y > 0.0 && at.y + at.height < bar, "{at:?}");
            assert!(at.x > 0.0 && at.x + at.width < width, "{at:?}");
            let foot = placed_in(footer(&app), size);
            assert!(foot.iter().all(|(s, _)| !s.contains("Could")), "{foot:?}");

            let mut live = Live::new(app);
            live.press(at.center_x(), at.center_y());
            live.release();
            // It fades out, then goes.
            let later = live.app.now + std::time::Duration::from_secs(1);
            let _ = live.app.frame(later);
            assert_eq!(live.app.notice, None, "{width}");
        }
        let size = Size::new(1200.0, 800.0);
        let mut app = touch_window(Default::default(), size, 1.0);
        app.notice = Some("Copied the path".into());
        assert!(message(&app).is_none());
        let foot = placed_in(footer(&app), size);
        assert!(foot.iter().any(|(s, _)| s == "Copied the path"), "{foot:?}");
    }

    /// Paint `app`'s window, `height` tall, to a PPM file at `out`.
    fn paint(app: &App, height: f32, out: &str) {
        use iced::advanced::renderer::Style;
        use iced::advanced::Layout;
        use iced::{mouse, Rectangle};
        let width = app.width;
        let mut r = renderer();
        let limits = Limits::new(Size::ZERO, Size::new(width, height));
        let mut el = view(app);
        let mut tr = Tree::new(el.as_widget());
        tr.diff(el.as_widget());
        let node = el.as_widget_mut().layout(&mut tr, &r, &limits);
        el.as_widget().draw(
            &tr,
            &mut r,
            &iced::Theme::Light,
            &Style::default(),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &Rectangle::new(iced::Point::ORIGIN, Size::new(width, height)),
        );
        let rgba = iced::advanced::renderer::Headless::screenshot(
            &mut r,
            Size::new(width as u32, height as u32),
            1.0,
            Color::WHITE,
        );
        let mut ppm = format!("P6 {} {} 255\n", width as u32, height as u32).into_bytes();
        for px in rgba.as_chunks::<4>().0 {
            ppm.extend_from_slice(&px[..3]);
        }
        std::fs::write(out, ppm).unwrap();
    }

    /// The bottom bars of the full window, the summon window and the settings screen, idle
    /// and while a walk runs, painted headless to `SHOT` (a folder; default /tmp/bars). Run:
    /// `cargo test -p dizzy-ui --lib -- --ignored bars_shot`.
    #[test]
    #[ignore]
    fn bars_shot() {
        let dir = std::env::var("SHOT").unwrap_or_else(|_| "/tmp/bars".into());
        std::fs::create_dir_all(&dir).unwrap();
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        for (name, summon, settings, width, walking) in [
            ("full", false, false, 1300.0, false),
            ("full-walk", false, false, 1300.0, true),
            ("summon", true, false, crate::shell::SUMMON.width, false),
            ("summon-walk", true, false, crate::shell::SUMMON.width, true),
            ("settings", false, true, 1300.0, false),
            ("settings-walk", false, true, 1300.0, true),
            (
                "summon-notice",
                true,
                false,
                crate::shell::SUMMON.width,
                true,
            ),
            ("narrow-notice", false, false, 800.0, true),
            ("mid", false, false, 900.0, false),
            ("narrow", false, false, 560.0, false),
        ] {
            let mut app = App::blank(engine::Engine::new(vec![home.clone()]));
            app.summon = summon;
            app.width = width;
            app.show_usage = true;
            app.usage = Some(crate::usage::Usage {
                ram: Some(142 << 20),
                disk: Some(88 << 20),
                cpu: Some(3.2),
            });
            app.status = if walking {
                Status::Indexing(Progress::listing(1_234_567, None))
            } else {
                Status::Ready {
                    entries: 2_345_678,
                    unsaved: None,
                }
            };
            app.line.text = "report".into();
            app.counts = Some(engine::TypeCounts {
                all: 1_234,
                ..Default::default()
            });
            app.list.put(
                0,
                vec![
                    item("report.pdf", "/home/ada/Documents", "report"),
                    item("report-final.docx", "/home/ada/Work", "report"),
                ],
                2,
            );
            if name.ends_with("notice") {
                app.engine.set_speed(engine::Speed::Background);
                app.notice = Some("Saved as @reports in Documents and Work folders".into());
            }
            if settings {
                let status = app.status.clone();
                let _ = app.update(Message::OpenSettings);
                app.status = status;
            }
            paint(
                &app,
                if summon { 460.0 } else { 700.0 },
                &format!("{dir}/{name}.ppm"),
            );
            app.engine.set_speed(engine::Speed::Auto);
        }
    }
}
