//! The indexing settings screen: what is left out of the index, what happens below folders
//! that cannot be opened, and which extra attributes are kept. It replaces the list while
//! open (Ctrl+, or the Settings button in the bottom bar; Esc or "Back to search" goes back), in
//! the same quiet language as the main window: one column of plain rows, no boxes, and a bottom
//! bar that says what a change will do and then shows the re-index it started.
//!
//! Changes are a draft until Apply, because applying re-reads the folders (all but a new share
//! rescan interval, which is only saved). Search keeps answering from the current index
//! meanwhile.

use std::path::PathBuf;

use iced::advanced::widget::operation::{scrollable, Operation};
use iced::widget::operation::{self, AbsoluteOffset};
use iced::widget::tooltip::Position;
use iced::widget::{button, column, container, row, sensor, text_input, Space};
use iced::{Alignment, Color, Element, Length, Padding, Task};

use crate::desk::Shortcut;
use crate::ease::Eases;
use crate::icons::{self, Dot};
use crate::places::{self, ShareState};
use crate::tokens::{self as tk, Tokens};
use crate::updates::{self, Check};
use crate::view::{
    capitalized, cut_label, fill, hfill, hline, icon, icon_button, icon_button_of, kbd, key_hint,
    label, mid, sans_width, thin_scrollable, Cut, MARK,
};
use crate::{counted, data, group, status, App, ForShell, Message, SANS_SEMIBOLD};
use engine::{
    HardDriveNeed, IndexMemory, MemoryLimit, MemorySettings, Profile, SettingsProblem, SlowDrive,
    Status, Storage,
};

mod inside;
mod look;

type El<'a> = Element<'a, Message>;

pub use appcore::settings::*;

/// What the page asks of the window.
#[derive(Debug, Clone)]
pub enum Msg {
    Edit(Edit),
    Page(Page),
    /// The engine took the rules, or said why not.
    Applied(Result<(), String>),
    /// Open the system's folder picker at a folder, to mark what is picked Index (true) or
    /// Leave out.
    Pick(PathBuf, bool),
    /// Ask the shell for the typed hotkey.
    SubmitHotkey,
    ResetHotkeys,
    /// Start in the tray when the user signs in, or stop.
    StartAtLogin(bool),
    /// Add `dz` to the shells (true) or take it out, with the `dizzy` beside the window.
    ShellJump(bool),
    /// Make accents count in searches, or not.
    MatchAccents(bool),
    /// Show copies of a file as one result, or not.
    MergeCopies(bool),
    AnswerSums(bool),
    RunCommands(bool),
    FindPages(bool),
    /// A memory limit or profile, which the engine saves and answers with `MemorySet`.
    Memory(MemorySettings),
    MemorySet(Result<(), String>),
    /// Open the system's folder picker for where the index is kept.
    PickIndexFolder,
    /// Keep the index in this folder, or in the default one.
    IndexFolder(Option<PathBuf>),
    IndexFolderSet(Result<(), String>),
    /// Show the app's own RAM, disk and CPU use in the bottom bar, or not.
    ShowUsage(bool),
    /// Open the folder with the settings files, or the one with the logs.
    OpenFolder(Folder),
    /// A change to the folders kept ready to search inside.
    Inside(crate::inside::Edit),
    /// Folders to offer for that.
    InsideOffered(Vec<PathBuf>),
    InsideSaved(Result<(), String>),
    /// Open the system's folder picker, for folders to add there, or to leave out of one.
    PickInside(Option<PathBuf>),
    /// Build the index again.
    Rebuild,
    /// Look for a newer version of the program.
    CheckForUpdates,
    UpdatesChecked,
    /// Make the drives' change journals larger.
    LengthenJournals,
    RaiseWatchLimit,
    /// Every setting on the page back to its default, but the folders.
    Reset,
}

/// The engine's problem with the settings as the screen words it, and its colour; `None`
/// for none, or for one shown elsewhere (an attribute this platform does not index is noted
/// under its switch).
fn problem_words(p: Option<&SettingsProblem>, t: Tokens) -> Option<(String, Color)> {
    let (why, tail, c) = match p? {
        SettingsProblem::Unreadable(why) => (
            why,
            "Apply below to save the settings shown here in its place.",
            t.danger,
        ),
        SettingsProblem::NotApplied(why) => (
            why,
            "Search works meanwhile, with the attributes the index has. Apply below to try again.",
            t.busy,
        ),
        SettingsProblem::NotOnThisPlatform(_) => return None,
    };
    let mut words = capitalized(why);
    words.push_str(". ");
    words.push_str(tail);
    Some((words, c))
}

// ---------- view ----------

/// On Android the page leaves out what only a computer has (a summon shortcut, hard drives,
/// mapped network shares) and says the rest in a phone's words.
const ANDROID: bool = cfg!(target_os = "android");

/// The sizes of text and controls: larger for a finger (`tk::sizes`).
fn body() -> f32 {
    tk::sizes().body
}
fn caption() -> f32 {
    tk::sizes().caption
}
fn heading() -> f32 {
    tk::sizes().heading
}
fn control() -> f32 {
    tk::sizes().control
}

/// Below this width the page is laid out for a phone held upright (Material's compact
/// width): one column across the whole window, a choice's name above its options, and a
/// readout's value under its name.
const PHONE_W: f32 = 600.0;

/// Whether the page is laid out for a phone (`PHONE_W`).
fn phone(app: &App) -> bool {
    app.width < PHONE_W
}

/// The page's margin at each side, and a card's padding inside its edge.
fn page_margin(app: &App) -> f32 {
    if phone(app) {
        tk::SPACE_LG
    } else {
        PAGE_GUTTER
    }
}
fn card_pad() -> f32 {
    if crate::system::touch() {
        tk::SPACE_LG
    } else {
        tk::SPACE_XL
    }
}

/// How wide a card's content is: the page's column less its margins and the card's padding,
/// and the section list's room in a window wide enough to show it.
fn card_room(app: &App) -> f32 {
    let nav = if app.narrow() { 0.0 } else { NAV_W };
    (app.width - nav - 2.0 * page_margin(app)).min(COLUMN) - 2.0 * card_pad()
}

/// The column's readable width.
const COLUMN: f32 = 640.0;
/// Between the section list and the page's column.
const PAGE_GUTTER: f32 = 2.0 * tk::SPACE_XXL;
/// The section list's width, at the left of a wide window.
const NAV_W: f32 = 184.0;
/// The hotkey field's least width, and the width of a field that adds a name or folder.
const HOTKEY_FIELD_W: f32 = 200.0;
const ADD_FIELD_W: f32 = 320.0;
/// A switch's height, and on a touch screen, where it is tapped.
const SWITCH_H: f32 = 16.0;
const TOUCH_SWITCH_H: f32 = 24.0;

fn switch_h() -> f32 {
    if crate::system::touch() {
        TOUCH_SWITCH_H
    } else {
        SWITCH_H
    }
}
/// The track's margin around a segmented choice's options (`styles::segments`).
const RING: f32 = 2.0;
/// The re-index progress bar.
const PROGRESS_W: f32 = 120.0;
const PROGRESS_H: f32 = 4.0;

/// The page's scrollable. Settings opens only in the full window, so one id serves.
fn page_id() -> iced::widget::Id {
    iced::widget::Id::new("settings-page")
}

/// What Tab steps through: the screen, and not the rest of the window under it.
fn scope_id() -> iced::widget::Id {
    iced::widget::Id::new("settings-scope")
}

/// Tab (Shift+Tab with `forward` false): focus the next control on the screen and scroll
/// the page to show it.
pub fn step(forward: bool) -> Task<Message> {
    crate::focus::step(scope_id(), page_id(), forward, scrolled)
}

/// Scroll the page to show the control in focus, if it is hidden: the field being typed in,
/// once a phone's keyboard has come up over it and the window has shrunk to what is left.
pub fn reveal_focused() -> Task<Message> {
    crate::focus::reveal(scope_id(), page_id(), scrolled)
}

/// Scrolls the page to `y`.
fn scrolled(y: f32) -> Box<dyn Operation> {
    let to = AbsoluteOffset {
        x: None,
        y: Some(y),
    };
    Box::new(scrollable::scroll_to(page_id(), to))
}

/// Scroll the page, where `Settings::page` says to.
pub fn scroll_to(y: Option<f32>) -> Task<Message> {
    match y {
        Some(y) => operation::scroll_to(
            page_id(),
            AbsoluteOffset {
                x: None,
                y: Some(y),
            },
        ),
        None => Task::none(),
    }
}

/// A section's part of the page, reporting its height so that the section list knows where
/// it starts.
fn measured<'a>(s: Section, content: impl Into<El<'a>>) -> El<'a> {
    sensor(content)
        .on_resize(move |size| Message::Settings(Msg::Page(Page::Measured(s, size.height))))
        .into()
}

pub fn view(app: &App) -> El<'_> {
    let t = app.tokens;
    let s = &app.settings;
    let d = &s.draft;

    let mut body = column![].width(Length::Fill).max_width(COLUMN);

    if Section::Summon.on_page() {
        body = body.push(measured(Section::Summon, hotkey(app)));
    }

    body = body.push(measured(Section::Look, look::section_of(app)));

    let mut search = vec![
        switch_row(
            t,
            "Match accents",
            "Off: resume finds résumé and Résumé. Case never counts. Type accents: or \
             noaccents: in a search to choose for that search alone.",
            String::new(),
            app.engine.match_accents(),
            |on| Message::Settings(Msg::MatchAccents(on)),
        ),
        switch_row(
            t,
            "Merge copies",
            "Files with the same name and size show as one result, with how many copies \
             there are; that number opens the list of where each one is.",
            String::new(),
            app.merge_copies,
            |on| Message::Settings(Msg::MergeCopies(on)),
        ),
        layouts_rows(app),
    ];
    if !ANDROID {
        search.push(switch_row(
            t,
            "Answer sums",
            "20% of 350, 72 kg to lb or roll 2d6 shows its answer above the files, and Enter \
             copies it. Off: only after an equals sign, as in =2+2.",
            String::new(),
            app.answer_sums,
            |on| Message::Settings(Msg::AnswerSums(on)),
        ));
        search.push(switch_row(
            t,
            "Run commands with >",
            "A > in front makes the rest a command, as in >ping example.com. Enter runs it in a \
             terminal, in your home folder; nothing runs before that.",
            String::new(),
            app.run_commands,
            |on| Message::Settings(Msg::RunCommands(on)),
        ));
    }
    if appcore::pages::offered() {
        search.push(switch_row(
            t,
            "Find system settings",
            "Typing bluetooth, wifi or display shows that page of the system's settings above the \
             files, and Enter opens it. Off: only after settings:, as in settings:sound.",
            String::new(),
            app.find_pages,
            |on| Message::Settings(Msg::FindPages(on)),
        ));
    }
    if let Some((words, c)) = problem_words(s.engine_problem.as_ref(), t) {
        search.push(
            container(note_text_owned(words, c))
                .padding([tk::SPACE_MD, 0.0])
                .into(),
        );
    }
    let search = boxed(t, section(t, Section::Search, ""), search);
    body = body.push(measured(Section::Search, search));

    body = body.push(measured(Section::Folders, folders(app)));
    if Section::Inside.on_page() {
        body = body.push(measured(Section::Inside, inside::section_of(app)));
    }

    let leave_head = section(
        t,
        Section::LeaveOut,
        "Left out entries are not found by search. Everything inside a left-out folder is left out too.",
    );
    let mut leave: Vec<El> = Vec::new();
    let left_out = |n: Option<u64>| match n {
        Some(n) if n > 0 => format!("{} left out in the last walk.", group(n)),
        _ => String::new(),
    };
    let r = s.report.as_ref();
    leave.push(switch_row(
        t,
        "System files and folders",
        if ANDROID {
            "What computers leave on cards and drives copied from them, such as .DS_Store, \
             Thumbs.db and $Recycle.Bin"
        } else {
            "/proc and /sys, $Recycle.Bin, System Volume Information, .DS_Store, Thumbs.db, \
             files Windows marks as system, and NAS snapshots, recycle bins and thumbnail folders"
        },
        left_out(r.map(|r| r.skipped_system)),
        d.skip_system,
        |on| Message::Settings(Msg::Edit(Edit::SkipSystem(on))),
    ));
    leave.push(switch_row(
        t,
        "Hidden files and folders",
        "Names starting with a dot, and entries marked hidden",
        left_out(r.map(|r| r.skipped_hidden)),
        d.skip_hidden,
        |on| Message::Settings(Msg::Edit(Edit::SkipHidden(on))),
    ));

    // Names: chips that wrap, then a field to add one.
    let mut names = column![sub(
        t,
        "By name",
        "Anywhere they appear. * and ? match any characters.",
    )];
    let chips = d
        .skip_names
        .iter()
        .enumerate()
        .fold(row![].spacing(tk::SPACE_SM), |r, (i, n)| {
            r.push(chip(
                t,
                n,
                card_room(app),
                Message::Settings(Msg::Edit(Edit::RemoveName(i))),
            ))
        })
        .wrap()
        .vertical_spacing(tk::SPACE_SM);
    names = names.push(container(chips).padding(Padding::ZERO.bottom(tk::SPACE_MD)));
    // The effect of the names: how often each matched in the last walk (a matched folder
    // counts once, without what is inside it).
    let matched: Vec<String> = s
        .report
        .iter()
        .flat_map(|rep| &rep.skipped_by_name)
        .filter(|(n, c)| *c > 0 && d.skip_names.contains(n))
        .map(|(n, c)| format!("{n} {}", group(*c)))
        .collect();
    if !matched.is_empty() {
        let words = format!("Matched in the last walk: {}", matched.join(" \u{b7} "));
        let words = note_text_owned(words, t.ink_faint);
        names = names.push(container(words).padding(Padding::ZERO.bottom(tk::SPACE_MD)));
    }
    names = names.push(add_field(
        t,
        "Add a name, such as target or *.tmp",
        &s.name_field,
        |v| Message::Settings(Msg::Edit(Edit::NameField(v))),
        Message::Settings(Msg::Edit(Edit::AddName)),
    ));
    if let Some(p) = &s.problem {
        names = names.push(container(note_text(p, t.danger)).padding([tk::SPACE_XS, 0.0]));
    }
    leave.push(
        container(names)
            .padding(Padding::ZERO.bottom(tk::SPACE_MD))
            .into(),
    );
    body = body.push(measured(Section::LeaveOut, boxed(t, leave_head, leave)));

    let unreadable = boxed(
        t,
        section(
            t,
            Section::Unreadable,
            if ANDROID {
                "What is inside them is private to the app or system that owns them, so it is \
                 never indexed."
            } else {
                "What is inside them cannot be read without admin rights, so it is never indexed."
            },
        ),
        vec![switch_row(
            t,
            "Show the folders themselves",
            "They appear in results by name, so you can tell they are there.",
            match r.map(|r| r.unreadable) {
                Some(n) if n > 0 => format!("{} met in the last walk.", group(n)),
                _ => String::new(),
            },
            d.show_unreadable,
            |on| Message::Settings(Msg::Edit(Edit::ShowUnreadable(on))),
        )],
    );
    body = body.push(measured(Section::Unreadable, unreadable));

    // The advanced group opens with a rule and a word on it, inside its first section so the
    // section list's jumps still land on each heading.
    let mut also = column![
        container(
            column![
                hline(t.divider, 1.0),
                label("Advanced", caption(), t.ink_faint),
                note_text(
                    "Most people never need these. The defaults suit almost everyone.",
                    t.ink_faint
                ),
            ]
            .spacing(tk::SPACE_SM),
        )
        .padding(Padding::ZERO.top(tk::SPACE_XXL)),
        section(
            t,
            Section::AlsoIndex,
            "Name, folder, size and date modified are always kept. Each extra detail makes the index a little larger.",
        )
    ];
    let mut extra: Vec<El> = Vec::new();
    for a in Attr::ALL {
        // An attribute this platform does not index says so under its switch, not as a
        // problem: the rest of the settings are in use.
        let here = if a == Attr::Owner && !engine::Attributes::OWNER_INDEXED {
            "Not indexed on Windows: reading the owner takes a security query per entry, \
             which would slow every walk down."
                .to_string()
        } else {
            String::new()
        };
        extra.push(switch_row(
            t,
            a.name(),
            a.note(),
            here,
            d.attributes.get(a),
            move |on| Message::Settings(Msg::Edit(Edit::Attr(a, on))),
        ));
    }
    also = also.push(card(t, extra));
    body = body.push(measured(Section::AlsoIndex, also));

    let (_, waiting) = unsaid(app);
    let background = boxed(
        t,
        section(
            t,
            Section::Background,
            "How Dizzy Spell keeps the index up to date without getting in your way. The first index always runs at full speed.",
        ),
        {
            let mut rows = vec![switch_row(
                t,
                "Run at low priority",
                if ANDROID {
                    "Updating the index gives way to whatever you are doing."
                } else {
                    "Updating the index gives way to whatever you are doing. On an idle PC it makes no difference."
                },
                String::new(),
                d.background.low_priority,
                |on| Message::Settings(Msg::Edit(Edit::LowPriority(on))),
            )];
            // A phone has no hard drive.
            if !ANDROID {
                rows.push(switch_row(
                    t,
                    "On hard drives, wait until the PC is idle",
                    "After a restart, folders on a hard drive are checked once the PC has been idle for a minute, so the disk stays quiet while you work. Search works from the saved index meanwhile.",
                    match waiting {
                        0 => String::new(),
                        1 => "One indexed folder is waiting now.".to_string(),
                        n => format!("{n} indexed folders are waiting now."),
                    },
                    d.background.wait_for_idle,
                    |on| Message::Settings(Msg::Edit(Edit::WaitForIdle(on))),
                ));
            }
            if cfg!(windows) {
                rows.push(switch_row(
                    t,
                    "Use administrator access",
                    "Rebuilding the index, adding a whole drive to it, or measuring a drive in the disk space window then reads the drive's own list of files instead of opening every folder. Disk space then also counts folders that only an administrator can open. Windows asks you each time. It pays off for whole drives; a few folders can be quicker without it. Dizzy Spell itself never runs as administrator.",
                    engine::admin::last_read()
                        .map_or_else(String::new, |r| crate::status::last_read_words(&r)),
                    d.admin_access,
                    |on| Message::Settings(Msg::Edit(Edit::AdminAccess(on))),
                ));
            }
            rows.extend(journal_row(app));
            rows.extend(watch_limit_row(app));
            rows
        },
    );
    body = body.push(measured(Section::Background, background));

    body = body.push(measured(Section::Memory, memory_rows(app)));

    body = body.push(measured(Section::Troubleshooting, troubleshooting(app)));
    body = body.push(measured(Section::About, about(app)));
    body = body.push(Space::new().height(tk::SPACE_XL));
    body = body.push(Space::new().height(tk::SPACE_XXL));

    let page = thin_scrollable(
        t,
        // The column starts a fixed gutter from the section list, as settings pages do,
        // rather than floating in the middle of whatever width is left.
        container(body)
            .width(Length::Fill)
            .padding([0.0, page_margin(app)])
            .align_x(Alignment::Start),
    )
    .id(page_id())
    .on_scroll({
        let nav = app.settings.nav.clone();
        move |v| {
            let max = (v.content_bounds().height - v.bounds().height).max(0.0);
            let y = v.absolute_offset().y;
            // Only a step that marks another section: the page redraws itself as it moves.
            if nav.moves(y, max) {
                Message::Settings(Msg::Page(Page::Scrolled(y, max)))
            } else {
                Message::Noop
            }
        }
    });
    let page = crate::quiet::quiet(page, |m| !matches!(m, Message::Noop));
    let page = crate::touch::pan(crate::steady::steady(app.width, page));
    // The section list, in a window wide enough to spare it the room. The page has the same place
    // beside it or alone, so that it stays scrolled as the window is resized past that width.
    let list: El = match app.narrow() {
        true => Space::new().into(),
        false => nav(app),
    };
    let middle = row![list, page];

    // The scope of Tab's steps (`step`).
    container(
        fill(
            column![
                header(app),
                container(middle).height(Length::Fill),
                footer(app)
            ],
            t.surface,
        )
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .id(scope_id())
    .into()
}

/// The section list down the left: a click scrolls to the section; the one being read is
/// tinted and set in semibold.
fn nav(app: &App) -> El<'_> {
    let t = app.tokens;
    let current = app.settings.nav.current();
    let items = Section::ALL
        .into_iter()
        .filter(|s| s.on_page())
        .flat_map(|s| {
            let on = s == current;
            let words = label(s.title(), body(), if on { t.ink } else { t.ink_muted });
            let item = button(if on { words.font(SANS_SEMIBOLD) } else { words })
                .width(Length::Fill)
                .padding([tk::SPACE_XS, tk::SPACE_MD])
                .on_press(Message::Settings(Msg::Page(Page::Jump(s))))
                .flat_eased(t, tk::RADIUS_SM, on);
            let item = ringed(t, tk::RADIUS_SM, item);
            // The advanced group starts under a label of its own.
            let group: Option<El> = (s == Section::ADVANCED).then(|| {
                container(label("Advanced", caption(), t.ink_faint))
                    .padding(
                        Padding::ZERO
                            .top(tk::SPACE_LG)
                            .left(tk::SPACE_MD)
                            .bottom(tk::SPACE_XXS),
                    )
                    .into()
            });
            // And ends before the last section, which is no setting.
            let item: El = match s {
                Section::About => container(item)
                    .padding(Padding::ZERO.top(tk::SPACE_LG))
                    .into(),
                _ => item,
            };
            group.into_iter().chain(std::iter::once(item))
        });
    container(column(items).spacing(tk::SPACE_XXS))
        .width(NAV_W)
        // Level with the first heading, which sits a section's gap down the page.
        .padding(Padding::ZERO.top(tk::SPACE_XXL).left(tk::SPACE_LG))
        .into()
}

/// The button that leaves Settings.
const BACK: &str = "Back to search";

fn header(app: &App) -> El<'_> {
    let t = app.tokens;
    let title = label("Settings", tk::sizes().query, t.ink).font(SANS_SEMIBOLD);
    let bar: El = if crate::system::touch() {
        // A phone's app bar: the way back is an arrow at the top left, as in every Android
        // app, tall enough for a finger; Back does the same.
        let target = tk::sizes().target;
        let back = ringed(
            t,
            target / 2.0,
            icon_button(t, icons::back(t.ink), Message::CloseSettings),
        );
        let back = crate::a11y::named(back, accesskit::Role::Button, BACK);
        container(
            row![back, title]
                .spacing(tk::SPACE_SM)
                .align_y(Alignment::Center),
        )
        .height(tk::QUERY_LINE - 1.0)
        .padding([0.0, tk::SPACE_XS])
        .align_y(Alignment::Center)
        .into()
    } else {
        // First in the line, where a way back is looked for, and with an edge of its own, so that
        // it reads as a button. The title stands over the page it names.
        let back = secondary(
            t,
            row![
                icon(icons::back(t.ink), tk::ICON),
                label(BACK, body(), t.ink).font(SANS_SEMIBOLD),
            ]
            .extend(key_hint(t, "Esc"))
            .spacing(tk::SPACE_SM)
            .align_y(Alignment::Center),
            Message::CloseSettings,
        );
        let back = crate::a11y::named(back, accesskit::Role::Button, BACK);
        container(
            row![back, title]
                .spacing(tk::SPACE_XL)
                .align_y(Alignment::Center),
        )
        .height(tk::QUERY_LINE - 1.0)
        .padding([0.0, tk::SPACE_XL])
        .align_y(Alignment::Center)
        .into()
    };
    column![bar, hline(t.divider, 1.0)].into()
}

/// The bottom bar, as the search window's (`bar`): the index's status and what it holds; the
/// draft's changes and Apply; or the re-index Apply started.
fn footer(app: &App) -> El<'_> {
    use crate::bar::{self, inset};
    let t = app.tokens;
    let s = &app.settings;
    let n = s.changes();
    let mut lead: Vec<El> = Vec::new();
    let mut note = None;
    let mut end: Vec<El> = Vec::new();

    if s.applying.as_ref().is_some_and(|a| !a.rewalk) {
        // Only saving: nothing is walked, so no progress to show.
        lead.push(inset(
            row![
                icon(icons::dot(Dot::Busy, t.busy), MARK),
                label("Saving…", caption(), t.ink_muted)
            ]
            .spacing(tk::SPACE_SM)
            .align_y(Alignment::Center),
        ));
    } else if s.applying.is_some() {
        let words = status::applying_words(&app.status);
        let mut r = row![
            icon(icons::dot(Dot::Busy, t.busy), MARK),
            label(words, caption(), t.ink_muted)
        ]
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center);
        if let Some(share) = app.status.progress().and_then(crate::pace::share) {
            r = r.push(progress(t, share));
        }
        lead.push(inset(r));
        note = Some(bar::cut_note(
            t,
            "Search keeps working meanwhile.".into(),
            t.ink_faint,
        ));
    } else if n > 0 || s.needs_apply() {
        // With no change, only what the engine reported is left to resolve.
        let what = counted(n as u64, "change");
        let (what, said, apply) = if n > 0 && s.rewalks() {
            (
                what,
                "Applying re-reads your folders. Search keeps working meanwhile.",
                "Apply and re-index",
            )
        } else if n > 0 {
            (what, "Nothing is re-indexed.", "Apply")
        } else {
            (
                "Settings need attention".to_string(),
                "Applying saves these settings and tries again.",
                "Apply",
            )
        };
        lead.push(inset(label(what, caption(), t.ink)));
        note = Some(match &s.refused {
            Some(why) => bar::cut_note(t, why.clone(), t.danger),
            None => bar::cut_note(t, said.into(), t.ink_muted),
        });
        if n > 0 {
            end.push(quiet(
                t,
                label("Discard", caption(), t.ink),
                false,
                Message::Settings(Msg::Edit(Edit::Discard)),
            ));
        }
        end.push(primary(t, apply, Message::Settings(Msg::Edit(Edit::Apply))));
    } else {
        // The same status as the search window's, then what the index holds, or what the
        // last Apply ended with.
        lead.push(bar::status(app));
        let held = match (&s.done, &app.status) {
            (Some(w), _) => Some(w.clone()),
            (None, Status::Ready { entries, .. }) => {
                let memory = s.index_memory.as_ref().map(|m| m.total());
                Some(status::held_words(*entries, memory))
            }
            _ => None,
        };
        note = held.map(|w| bar::cut_note(t, w, t.ink_muted));
    }
    bar::bar(app, lead, note, end, true)
}

/// The memory limit choices, in MiB (`None` for Auto), and their names. No 256 MB step:
/// below 512 MB only the tiny profile fits, and the file still takes any
/// value from `MemoryLimit::MIN`.
const LIMIT_CHOICES: [(Option<u64>, &str); 6] = [
    (None, "Auto"),
    (Some(512), "512 MB"),
    (Some(1024), "1 GB"),
    (Some(2048), "2 GB"),
    (Some(4096), "4 GB"),
    (Some(8192), "8 GB"),
];

/// What the screen says when the layout chosen is not the one in use: the change waits for
/// the next start, and the index keeps its layout until then. `None` when they agree.
pub fn pending_layout(chosen: Profile, in_use: Option<Profile>) -> Option<String> {
    let u = in_use?;
    if u == chosen {
        return None;
    }
    Some(format!(
        "Saved. {} takes over the next time Dizzy Spell starts; until then the index stays {}.",
        status::profile_name(chosen),
        status::profile_name(u)
    ))
}

/// What each profile does, then what it costs.
pub fn profile_note(p: Profile) -> &'static str {
    match p {
        Profile::Auto => "Picked for you from the memory limit and your disk.",
        Profile::Full => "Everything in memory: the fastest, and the most memory.",
        Profile::Packed => "About a third less memory; some large searches are a little slower.",
        Profile::RowsOnDisk => {
            "Names in memory, the rest read from disk as needed. Best on an SSD."
        }
        Profile::Tiny => "The least memory, a few tens of MB; slower counts. SSD only.",
    }
}

/// What the Memory section says when the index is saved on a hard drive: why it stays in
/// memory, what the limit chosen costs there, and the limit to ask for.
#[derive(Debug, PartialEq, Eq)]
pub struct HardDriveAdvice {
    pub note: String,
    /// A warning, and whether it is a danger (the limit cannot be kept, or searches read the
    /// disk).
    pub warning: Option<(String, bool)>,
    /// The limit to offer: what the index needs at full speed.
    pub ask: Option<u64>,
}

pub fn hard_drive_advice(need: &HardDriveNeed, m: MemorySettings) -> HardDriveAdvice {
    let network = need.on == SlowDrive::Network;
    let (note, drive) = match need.on {
        SlowDrive::HardDrive => (
            "The index is on a hard drive, so it stays in memory: reading it from a hard drive \
             costs up to a second a search.",
            "a hard drive",
        ),
        SlowDrive::Network => (
            "The index is on a network drive, so it stays in memory: searches do not wait on the \
             network, and go on while the drive is away. Whoever can open that folder can read \
             the names of your files there.",
            "a network drive",
        ),
    };
    let note = note.to_string();
    let (full, floor) = (data::size(need.full), data::size(need.floor));
    let limit = m.limit.bytes();
    let under = limit.is_some_and(|l| l < need.full);
    let (warning, ask) = match m.profile {
        Profile::RowsOnDisk if !network => (
            Some((
                "Rows on disk reads the hard drive as you search, up to a second a search. \
                 Auto keeps the index in memory."
                    .to_string(),
                true,
            )),
            None,
        ),
        Profile::Full if under => (
            Some((
                format!("Fastest keeps the whole index in memory: it uses about {full} whatever the limit."),
                false,
            )),
            Some(need.full),
        ),
        _ if limit.is_some_and(|l| l < need.floor) => (
            Some((
                format!(
                    "This limit is below what the index needs on {drive}, about {floor} \
                     packed and compressed, so it will use that much anyway. Allow {full} for \
                     full speed."
                ),
                true,
            )),
            Some(need.full),
        ),
        _ if under => (
            Some((
                format!(
                    "To fit this limit the index is packed and its names compressed, so some \
                     searches are slower. At full speed it needs about {full}."
                ),
                false,
            )),
            Some(need.full),
        ),
        _ => (None, None),
    };
    HardDriveAdvice { note, warning, ask }
}

/// The memory limit and profile, applied at once, and what the index takes now.
fn memory_rows(app: &App) -> El<'_> {
    let t = app.tokens;
    let s = &app.settings;
    let m = s.memory;
    let mut col = column![section(
        t,
        Section::Memory,
        "How much memory search may use. With less than it needs, part of the index stays on disk and some searches get slower.",
    )];
    if m.profile == Profile::Tiny {
        col = col.push(note_text(
            "Smallest reads the index from disk and keeps only recent changes in memory.",
            t.ink_faint,
        ));
    }

    // The limit: the choices, and a value set in the file shown as it is.
    let mib = m.limit.bytes().map(|b| b >> 20);
    // A value set in the file shows first, as it is.
    let own = mib
        .filter(|v| !LIMIT_CHOICES.iter().any(|&(c, _)| c == Some(*v)))
        .map(|v| (data::size(v << 20), true, Message::Settings(Msg::Memory(m))));
    let limits = own.into_iter().chain(LIMIT_CHOICES.map(|(c, name)| {
        let limit = c.map_or(MemoryLimit::Auto, |v| MemoryLimit::Bytes(v << 20));
        (
            name.to_string(),
            c == mib,
            Message::Settings(Msg::Memory(MemorySettings { limit, ..m })),
        )
    }));
    let limit_row: El = container(choice_row(t, "Memory limit", card_room(app), limits))
        .padding([tk::SPACE_MD, 0.0])
        .into();

    let layouts = Profile::ALL.map(|p| {
        (
            status::profile_name(p).to_string(),
            p == m.profile,
            Message::Settings(Msg::Memory(MemorySettings { profile: p, ..m })),
        )
    });
    let mut store = column![
        container(choice_row(t, "Storage", card_room(app), layouts))
            .padding(Padding::ZERO.top(tk::SPACE_MD)),
        note_text(profile_note(m.profile), t.ink_muted),
    ];
    if let Some(words) = pending_layout(m.profile, s.in_use.map(|u| u.in_use)) {
        store = store.push(
            container(note_text_owned(words, t.spell)).padding(Padding::ZERO.top(tk::SPACE_XS)),
        );
    }
    if let Some(need) = &s.hard_drive {
        let a = hard_drive_advice(need, m);
        store = store.push(
            container(note_text_owned(a.note, t.ink_muted))
                .padding(Padding::ZERO.top(tk::SPACE_MD)),
        );
        if let Some((w, danger)) = a.warning {
            store = store.push(note_text_owned(w, if danger { t.danger } else { t.ink }));
        }
        if let Some(b) = a.ask {
            store = store.push(
                container(quiet(
                    t,
                    label(format!("Allow {}", data::size(b)), caption(), t.spell),
                    false,
                    Message::Settings(Msg::Memory(MemorySettings {
                        limit: MemoryLimit::Bytes(b),
                        ..m
                    })),
                ))
                .padding([tk::SPACE_XS, 0.0]),
            );
        }
    }
    if let Some(p) = &s.memory_problem {
        store = store.push(container(note_text(p, t.danger)).padding([tk::SPACE_XS, 0.0]));
    }

    let store = container(store).padding(Padding::ZERO.bottom(tk::SPACE_MD));
    let mut now: Vec<El> = Vec::new();
    let stacked = phone(app);
    if let Some(u) = s.in_use {
        // The choice to come is said under the choices.
        let now_held = Storage {
            chosen: u.in_use,
            ..u
        };
        let held = status::storage_words(&now_held);
        now.push(readout(t, stacked, "Storage", held));
    }
    if let Some(b) = s.app_memory {
        // What Task Manager shows: the index is only part of it. The window, its fonts and
        // pictures, previews and the graphics driver's buffers make up the rest.
        now.push(readout(t, stacked, "Whole app in memory", data::size(b)));
    }
    now.push(readout(
        t,
        stacked,
        "Index in memory",
        memory_words(s.index_memory.as_ref()),
    ));
    now.push(readout(
        t,
        stacked,
        "Index on disk",
        match s.index_disk {
            None => "Looking".to_string(),
            Some(None | Some(0)) => "Not saved".to_string(),
            Some(Some(b)) => data::size(b),
        },
    ));
    if let Some(f) = s
        .index_folder
        .as_ref()
        .filter(|_| !cfg!(target_os = "android"))
    {
        now.push(index_folder_row(app, f));
    }
    now.push(switch_row(
        t,
        "Show use in the bottom bar",
        "The app's own memory, the index on disk and its share of the processor, read every \
         few seconds.",
        String::new(),
        app.show_usage,
        |on| Message::Settings(Msg::ShowUsage(on)),
    ));
    col.push(card(t, vec![limit_row, store.into()]))
        .push(sub(t, "The index now", ""))
        .push(card(t, now))
        .into()
}

/// Where the index is kept, with the buttons to keep it elsewhere.
fn index_folder_row<'a>(app: &'a App, f: &'a engine::IndexFolder) -> El<'a> {
    let t = app.tokens;
    let choose = secondary(
        t,
        label("Choose…", caption(), t.ink),
        Message::Settings(Msg::PickIndexFolder),
    );
    let back = (!f.default).then(|| {
        secondary(
            t,
            label("Use the default", caption(), t.ink),
            Message::Settings(Msg::IndexFolder(None)),
        )
    });
    let mut col = column![
        row![label("Index folder", body(), t.ink), hfill()]
            .push(back)
            .push(choose)
            .spacing(tk::SPACE_MD)
            .align_y(Alignment::Center),
        note_text_owned(places::path_words(&f.now), t.ink_muted),
    ]
    .spacing(tk::SPACE_XS);
    if let Some(next) = &f.next {
        col = col.push(note_text_owned(
            format!(
                "Saved. The index moves to {} the next time Dizzy Spell starts.",
                places::path_words(next)
            ),
            t.spell,
        ));
    }
    for p in [&app.settings.index_folder_problem, &f.problem]
        .into_iter()
        .flatten()
    {
        col = col.push(note_text(p, t.danger));
    }
    container(col).padding([tk::SPACE_MD, 0.0]).into()
}

/// The index's memory as the readout says it: the total, then the parts over 1% of it.
pub fn memory_words(m: Option<&IndexMemory>) -> String {
    let Some(m) = m else {
        return "Nothing indexed yet".to_string();
    };
    let total = m.total();
    let parts: Vec<String> = [
        ("names", m.names + m.name_helpers),
        ("folders", m.folders),
        ("rows", m.rows),
        ("name lists", m.postings),
        ("recent changes", m.changes),
    ]
    .into_iter()
    .filter(|&(_, b)| b * 100 > total)
    .map(|(n, b)| format!("{n} {}", data::size(b)))
    .collect();
    if parts.is_empty() {
        data::size(total)
    } else {
        format!("{} ({})", data::size(total), parts.join(" \u{b7} "))
    }
}

/// A readout: a name on the left, its value on the right, wrapped where it is long; on a
/// phone (`stacked`), the value under the name.
fn readout<'a>(t: Tokens, stacked: bool, name: &'a str, value: String) -> El<'a> {
    if stacked {
        return container(
            column![
                label(name, body(), t.ink),
                note_text_owned(value, t.ink_muted)
            ]
            .spacing(tk::SPACE_XXS),
        )
        .padding([tk::SPACE_MD, 0.0])
        .into();
    }
    // As tall as the other rows, taller where the value wraps.
    let pad = (setting_row() - tk::line(body())) / 2.0;
    container(
        row![
            label(name, body(), t.ink),
            note(value, t.ink_muted)
                .width(Length::Fill)
                .align_x(Alignment::End)
        ]
        .spacing(tk::SPACE_LG)
        .align_y(Alignment::Center),
    )
    .padding([pad, 0.0])
    .into()
}

/// A shortcut: a recorder, not a text field. Click it, press the keys.
fn shortcut_row(app: &App, which: Shortcut) -> El<'_> {
    let t = app.tokens;
    let (now, name, does) = match which {
        Shortcut::Search => (
            &app.hotkey,
            "Open search from anywhere",
            "Shows the small search window over any app. Click to change the keys.",
        ),
        Shortcut::Processes => (
            &app.programs_hotkey,
            "Open processes from anywhere",
            "Shows what is running, the heaviest first, in the small search window.",
        ),
    };
    let recording = app.recording == Some(which);
    let off = now.words.is_empty();
    let shown: El = if recording {
        label("Press the new shortcut…", body(), t.spell).into()
    } else if off {
        label("Off", body(), t.ink_muted).into()
    } else {
        let keys = now.words.split('+').map(|k| kbd(t, k.trim()));
        row(keys.collect::<Vec<_>>())
            .spacing(tk::SPACE_XXS)
            .align_y(Alignment::Center)
            .into()
    };
    // As wide as its keys need: Ctrl+Alt+Shift+Backspace takes more than most.
    let keys = now.words.split('+');
    let keys_w: f32 = keys
        .map(|k| crate::view::kbd_width(k.trim()) + tk::SPACE_XXS)
        .sum();
    let field_w = HOTKEY_FIELD_W.max(keys_w + 2.0 * tk::SPACE_MD);
    let field = button(mid(shown))
        .width(field_w)
        .height(control() + 6.0)
        .padding([0.0, tk::SPACE_MD])
        .on_press(Message::RecordHotkey((!recording).then_some(which)))
        .style(crate::styles::outlined(t, tk::RADIUS_SM, recording));
    // While it records, Space and Enter (with Shift) are keys of the shortcut.
    let field = if recording {
        crate::focus::ringed_deaf(tk::RADIUS_SM, t.spell, field)
    } else {
        ringed(t, tk::RADIUS_SM, field)
    };
    let spoken = if recording {
        "Press the new shortcut".to_string()
    } else if off {
        format!("{name}, off")
    } else {
        format!("{name}, {}", now.words)
    };
    let field = crate::a11y::named(field, accesskit::Role::Button, spoken);
    let note = if recording {
        "Hold Ctrl, Alt, Shift or the Windows key and press a key. Esc cancels."
    } else {
        does
    };
    let words = column![label(name, body(), t.ink), note_text(note, t.ink_faint)]
        .spacing(tk::SPACE_XXS)
        .width(Length::Fill);
    let mut keys = row![field].spacing(tk::SPACE_LG).align_y(Alignment::Center);
    let undo = match which {
        Shortcut::Search => (now.words != crate::desk::DEFAULT_HOTKEY)
            .then_some(("Reset", Some(crate::desk::DEFAULT_HOTKEY.to_string()))),
        Shortcut::Processes => (!off).then_some(("Turn off", None)),
    };
    if let Some((what, to)) = undo.filter(|_| !recording) {
        let set = Message::Shell(ForShell::SetHotkey(which, to));
        keys = keys.push(quiet(t, label(what, caption(), t.ink_muted), false, set));
    }
    // A long shortcut in a narrow window goes under its words.
    let r: El = if field_w > card_room(app) / 2.0 {
        column![words, keys].spacing(tk::SPACE_SM).into()
    } else {
        row![words, keys]
            .spacing(tk::SPACE_LG)
            .align_y(Alignment::Center)
            .into()
    };
    let mut c = column![container(r).padding([tk::SPACE_MD, 0.0])];
    if let Some(why) = &now.trouble {
        c = c.push(
            container(note_text(why, t.ink_muted)).padding(Padding::ZERO.bottom(tk::SPACE_MD)),
        );
    }
    c.into()
}

/// The shortcuts that work in any app, and what starts with the system: applied at once, outside
/// the indexing draft.
fn hotkey(app: &App) -> El<'_> {
    let t = app.tokens;
    let mut rows = vec![shortcut_row(app, Shortcut::Search)];
    if let Some(now) = &app.win_key {
        rows.push(switch_row(
            t,
            "Open search with the Windows key",
            "Tap the key on its own and search opens instead of the Start menu, which Ctrl+Esc \
             still opens. Win+E and other combinations work as before, and so does the shortcut \
             above.",
            now.trouble
                .as_ref()
                .map_or_else(String::new, |why| format!("Could not turn it on: {why}")),
            now.on,
            |on| Message::Shell(ForShell::SetWinKey(on)),
        ));
    }
    if crate::procs::offered() {
        rows.push(shortcut_row(app, Shortcut::Processes));
    }
    if let Some(on) = app.start_at_login {
        rows.push(switch_row(
            t,
            crate::autostart::label(),
            "Starts in the tray when you sign in, so the shortcut works from the start and the \
             index is up to date when you first search.",
            app.autostart_trouble
                .as_ref()
                .map_or_else(String::new, |why| format!("Could not change it: {why}")),
            on,
            |on| Message::Settings(Msg::StartAtLogin(on)),
        ));
    }
    if dizzy_beside().is_some() {
        rows.push(shells_row(app));
    }
    boxed(t, section(t, Section::Summon, ""), rows)
}

/// The `dizzy` command line beside this program, as an installer or the Linux tarball puts
/// it. Looked for once: Settings asks on every draw.
fn dizzy_beside() -> Option<&'static std::path::Path> {
    static BESIDE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let look = || {
        let name = if cfg!(windows) { "dizzy.exe" } else { "dizzy" };
        let d = std::env::current_exe().ok()?.parent()?.join(name);
        d.is_file().then_some(d)
    };
    BESIDE.get_or_init(look).as_deref()
}

/// Run `dizzy init --install` (or `--uninstall`) and say what it said: for the Settings row,
/// off the window's thread.
pub fn shells(on: bool) -> String {
    let Some(dizzy) = dizzy_beside() else {
        return "The dizzy command is not beside this program.".into();
    };
    let mut cmd = std::process::Command::new(dizzy);
    cmd.args(["init", if on { "--install" } else { "--uninstall" }]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match cmd.output() {
        Ok(o) => {
            let out = String::from_utf8_lossy(&o.stdout);
            let err = String::from_utf8_lossy(&o.stderr);
            let changed = out
                .lines()
                .filter(|l| l.starts_with("added to") || l.starts_with("removed from"))
                .count();
            match (o.status.success(), on, changed) {
                (true, true, 0) => "Already set up. Open a new terminal to use dz.".into(),
                (true, true, n) => format!(
                    "Added to {n} shell{}. Open a new terminal, then dz <words> jumps.",
                    if n == 1 { "" } else { "s" }
                ),
                (true, false, 0) => "Not set up in any shell.".into(),
                (true, false, _) => "Removed from your shells.".into(),
                (false, ..) => err.trim().trim_start_matches("dizzy: ").to_string(),
            }
        }
        Err(e) => e.to_string(),
    }
}

/// `dz` in the terminal: added to or removed from the shells' startup files on request.
fn shells_row(app: &App) -> El<'_> {
    let t = app.tokens;
    let note = "Adds dz to PowerShell and your other shells: dz <words> jumps to the folder you \
                use most that matches, dzi asks which.";
    let mut c = column![
        label("Jump to folders from a terminal", body(), t.ink),
        note_text(note, t.ink_faint)
    ]
    .spacing(tk::SPACE_XXS)
    .width(Length::Fill);
    if let Some(said) = &app.shells_said {
        c = c.push(note_text(said, t.ink_muted));
    }
    let r = row![
        c,
        secondary(
            t,
            label("Add", caption(), t.ink),
            Message::Settings(Msg::ShellJump(true))
        ),
        quiet(
            t,
            label("Remove", caption(), t.ink_muted),
            false,
            Message::Settings(Msg::ShellJump(false)),
        ),
    ]
    .spacing(tk::SPACE_SM)
    .align_y(Alignment::Center);
    container(r).padding([tk::SPACE_MD, 0.0]).into()
}

/// What the page shows that no message tells of: where a look for a new version is at, and how
/// many folders wait for the PC to be idle. It is asked for again while the page shows
/// (`App::tick_settings`).
pub(crate) fn unsaid(app: &App) -> (Check, u64) {
    let waiting = app.engine.watch_stats().map_or(0, |w| {
        w.waiting_for_idle
            .load(std::sync::atomic::Ordering::Relaxed)
    });
    (crate::updates::check(), waiting)
}

/// What the page says of new versions, for a copy that updates itself (`installed`) or not.
fn updates_words(check: &Check, installed: bool) -> String {
    match check {
        Check::Quiet if ANDROID => "This app has no access to the internet, so it cannot look \
             for a new version itself."
            .into(),
        Check::Quiet if installed => "Looks for a new version once a day, downloads it in the \
             background and puts it in when Dizzy Spell next quits or starts."
            .into(),
        Check::Quiet => "This copy does not update itself.".into(),
        Check::Looking => "Looking for a new version\u{2026}".into(),
        Check::Newest => "You\u{2019}re up to date.".into(),
        Check::Out(v) => format!("Version {v} is out."),
        Check::Downloading(v) => format!("Downloading version {v}\u{2026}"),
        Check::Ready(v) => {
            format!("Version {v} is ready. It goes in when Dizzy Spell next quits or starts.")
        }
        Check::Failed(why) => why.clone(),
    }
}

/// The version of the program, whether there is a newer one, and the button that finds out or
/// gets it.
fn about(app: &App) -> El<'_> {
    let t = app.tokens;
    let check = &app.settings_unsaid.0;
    let ink = match check {
        Check::Quiet => t.ink_faint,
        Check::Failed(_) => t.danger,
        _ => t.ink_muted,
    };
    let words = note_text_owned(updates_words(check, updates::installed()), ink);
    let browser = || Message::OpenLink(updates::NEWEST.to_string());
    let button = match check {
        _ if ANDROID => Some(("Open the newest release", browser())),
        Check::Out(_) => Some(("Open the download page", browser())),
        Check::Ready(_) => Some(("Restart now", Message::Shell(ForShell::RestartToUpdate))),
        Check::Looking | Check::Downloading(_) => None,
        Check::Quiet | Check::Newest | Check::Failed(_) => {
            Some(("Check for updates", Message::Settings(Msg::CheckForUpdates)))
        }
    };
    let button = button.map(|(name, msg)| secondary(t, label(name, caption(), t.ink), msg));
    let version = action_row(
        app,
        format!("Dizzy Spell {}", updates::VERSION),
        vec![words],
        button.into_iter().collect(),
    );
    boxed(t, section(t, Section::About, ""), vec![version])
}

/// For when something is wrong: what draws the windows, where the settings and logs are, the
/// index built again, and the settings back to their defaults.
fn troubleshooting(app: &App) -> El<'_> {
    let t = app.tokens;
    let s = &app.settings;
    let mut rows: Vec<El> = Vec::new();

    // A phone has one graphics driver, its system's, and keeps an app's files to the app.
    if !ANDROID {
        let mut words = vec![];
        let mut buttons = vec![];
        if let Some(d) = crate::renderer::drawing() {
            words.push(note_text(&d.words, t.ink_faint));
            if d.again {
                buttons.push(secondary(
                    t,
                    label("Restart and try again", caption(), t.ink),
                    Message::Shell(ForShell::TryGraphics),
                ));
            }
        }
        rows.push(action_row(app, "Graphics card", words, buttons));

        let mut words = vec![note_text(
            "advanced.conf in the settings folder has a few more options, such as drawing \
             without the graphics card. The logs tell of crashes, slow starts and \
             freezes.",
            t.ink_faint,
        )];
        let advanced = crate::advanced::get();
        words.extend(advanced.problems.iter().map(|p| note_text(p, t.danger)));
        if let Some(why) = &s.folder_problem {
            words.push(note_text(why, t.danger));
        }
        let folder = |words, folder| {
            secondary(
                t,
                label(words, caption(), t.ink),
                Message::Settings(Msg::OpenFolder(folder)),
            )
        };
        rows.push(action_row(
            app,
            "Settings and log files",
            words,
            vec![
                folder("Settings folder", Folder::Settings),
                folder("Logs folder", Folder::Logs),
            ],
        ));
    }

    let mut words = vec![note_text(
        "Reads every folder again and makes a new index, for when results are missing or \
         wrong. Search works meanwhile.",
        t.ink_faint,
    )];
    let running = s.rebuild == Some(Rebuild::Running);
    let busy = match &app.status {
        _ if running && app.reading.is_some() => app
            .reading
            .map(|r| format!("{}.", crate::status::reading_words(r))),
        _ if running => Some(status::rebuilding_words(&app.status)),
        Status::Idle | Status::Indexing(_) | Status::CatchingUp(_) => {
            Some("The index is being brought up to date now.".to_string())
        }
        _ => None,
    };
    let mut buttons = vec![];
    match (&busy, &s.rebuild) {
        (Some(busy), _) => words.push(note_text_owned(busy.clone(), t.ink_muted)),
        (None, said) => {
            match said {
                Some(Rebuild::Done(0)) => words.push(note_text("Rebuilt.", t.ink_muted)),
                Some(Rebuild::Done(n)) => words.push(note_text_owned(
                    format!("Rebuilt, with {}.", status::entries_words(*n)),
                    t.ink_muted,
                )),
                Some(Rebuild::Failed(why)) => words.push(note_text_owned(
                    format!("Not rebuilt: {why}. The index is as it was."),
                    t.danger,
                )),
                _ => {}
            }
            buttons.push(secondary(
                t,
                label("Rebuild", caption(), t.ink),
                Message::Settings(Msg::Rebuild),
            ));
        }
    }
    rows.push(action_row(app, "Rebuild the index", words, buttons));

    let mut words = vec![note_text(
        if ANDROID {
            "Appearance, search, indexing rules and memory go back to their defaults. Your \
             folders, saved filters and history stay."
        } else {
            "Shortcut, appearance, search, indexing rules and memory go back to their \
             defaults. Your folders, saved filters and history stay."
        },
        t.ink_faint,
    )];
    let mut buttons = vec![];
    if s.applying.is_some() {
        words.push(note_text(
            if s.was_reset {
                "Reset. The index follows."
            } else {
                "The last change is being applied now."
            },
            t.ink_muted,
        ));
    } else if s.confirm_reset {
        words.push(note_text(
            "Reset all of these now? There is no undo.",
            t.ink,
        ));
        // Cancel last, where "Reset…" was: a double click there resets nothing.
        buttons.push(primary(t, "Reset", Message::Settings(Msg::Reset)));
        buttons.push(secondary(
            t,
            label("Cancel", caption(), t.ink),
            Message::Settings(Msg::Page(Page::ConfirmReset(false))),
        ));
    } else {
        // Rules that could not be applied say why themselves.
        if s.was_reset && s.changes() == 0 {
            words.push(note_text("Reset.", t.ink_muted));
        }
        buttons.push(secondary(
            t,
            label("Reset\u{2026}", caption(), t.ink),
            Message::Settings(Msg::Page(Page::ConfirmReset(true))),
        ));
    }
    rows.push(action_row(app, "Reset settings", words, buttons));

    boxed(t, section(t, Section::Troubleshooting, ""), rows)
}

/// How far back the drives' change journals reach, where there are any (Windows), and the button
/// that makes those larger that fall short.
fn journal_row(app: &App) -> Option<El<'_>> {
    let (s, t) = (&app.settings, app.tokens);
    if s.journals.is_empty() {
        return None;
    }
    let mut words = vec![
        note_text(
            "Windows keeps a record of what changes on each drive, and Dizzy Spell reads it when it starts. After a break longer than the record goes back, it looks through every folder instead.",
            t.ink_faint,
        ),
        note_text_owned(crate::status::journal_words(&s.journals), t.ink_muted),
    ];
    let mut buttons = vec![];
    if s.lengthening == Some(Asking::Running) {
        words.push(note_text("Waiting for Windows.", t.ink_muted));
    } else if let Some(more) = crate::status::longer_journals_words(&s.journals) {
        words.push(note_text_owned(more, t.ink_faint));
        buttons.push(secondary(
            t,
            label("Make larger", caption(), t.ink),
            Message::Settings(Msg::LengthenJournals),
        ));
    }
    match &s.lengthening {
        Some(Asking::Declined) => words.push(note_text(
            "Windows was told no, so nothing changed.",
            t.ink_muted,
        )),
        Some(Asking::Failed(why)) => words.push(note_text_owned(
            format!("Not made larger: {why}."),
            t.danger,
        )),
        _ => {}
    }
    Some(action_row(app, "Catching up after a break", words, buttons))
}

/// Where folders go without a watch (Linux), what a higher limit would do, and the button that
/// asks for it.
fn watch_limit_row(app: &App) -> Option<El<'_>> {
    let (s, t) = (&app.settings, app.tokens);
    let short = s.watch_room.as_ref().filter(|r| r.is_short());
    let asked = s.raising.as_ref();
    let (mut words, mut buttons) = (vec![], vec![]);
    match (asked, short) {
        (None, None) => return None,
        (Some(Asking::Running), _) => words.push(note_text(
            "Waiting for an administrator\u{2019}s password.",
            t.ink_muted,
        )),
        (Some(Asking::Done), _) => words.push(note_text(
            if s.watch_room.is_some_and(|r| r.polled > 0) {
                "Raised. As many folders as the limit has room for get a watch now, one after another."
            } else {
                "Raised. The folders without a watch get one now, one after another."
            },
            t.ink_muted,
        )),
        (_, Some(r)) => {
            words.push(note_text_owned(
                crate::status::watch_room_words(r),
                t.ink_muted,
            ));
            words.extend(
                crate::status::higher_limit_words(r).map(|w| note_text_owned(w, t.ink_faint)),
            );
            buttons.push(secondary(
                t,
                label("Raise the limit", caption(), t.ink),
                Message::Settings(Msg::RaiseWatchLimit),
            ));
        }
        _ => {}
    }
    match asked {
        Some(Asking::Declined) => words.push(note_text(
            "There was no password, so nothing changed.",
            t.ink_muted,
        )),
        Some(Asking::Failed(why)) => {
            words.push(note_text_owned(format!("Not raised: {why}."), t.danger));
            let by_hand = short.map(|r| {
                let wanted = r.wanted;
                format!("In a terminal, \u{201c}sudo sysctl fs.inotify.max_user_watches={wanted}\u{201d} raises it until the next restart.")
            });
            words.extend(by_hand.map(|w| note_text_owned(w, t.ink_muted)));
        }
        _ => {}
    }
    Some(action_row(app, "Noticing changes", words, buttons))
}

/// A row that does something: its name, words about it, and its buttons at the right, or
/// under the words in a window as narrow as a phone.
fn action_row<'a>(
    app: &App,
    name: impl iced::widget::text::IntoFragment<'a>,
    words: Vec<El<'a>>,
    buttons: Vec<El<'a>>,
) -> El<'a> {
    let t = app.tokens;
    let words = column![label(name, body(), t.ink)]
        .extend(words)
        .spacing(tk::SPACE_XXS)
        .width(Length::Fill);
    let any = !buttons.is_empty();
    let buttons = row(buttons)
        .spacing(tk::SPACE_SM)
        .align_y(Alignment::Center);
    let r: El = if !any {
        words.into()
    } else if phone(app) {
        column![words, buttons].spacing(tk::SPACE_SM).into()
    } else {
        row![words, buttons]
            .spacing(tk::SPACE_LG)
            .align_y(Alignment::Center)
            .into()
    };
    container(r).padding([tk::SPACE_MD, 0.0]).into()
}

/// A section's heading and, under it, what the section is about.
fn section<'a>(t: Tokens, s: Section, note: &'a str) -> El<'a> {
    let mut c =
        column![label(s.title(), heading(), t.ink).font(SANS_SEMIBOLD)].spacing(tk::SPACE_XS);
    if !note.is_empty() {
        c = c.push(note_text(note, t.ink_muted));
    }
    container(c)
        .padding(Padding::ZERO.top(tk::SPACE_XXL).bottom(tk::SPACE_SM))
        .into()
}

/// A section on the page: its heading, then its rows in one card, a divider between each
/// two, as system settings pages group them.
fn boxed<'a>(t: Tokens, head: El<'a>, rows: Vec<El<'a>>) -> El<'a> {
    column![head, card(t, rows)].into()
}

/// Rows in a card: a raised fill with a hairline, and a divider between each two.
fn card<'a>(t: Tokens, rows: Vec<El<'a>>) -> El<'a> {
    let mut c = column![];
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            c = c.push(hline(t.divider, 1.0));
        }
        c = c.push(r);
    }
    container(c)
        .padding([0.0, card_pad()])
        .width(Length::Fill)
        .style(crate::styles::card(t))
        .into()
}

/// A smaller heading inside a section, its note beside it, or under it on a touch screen,
/// where the text is larger and the window narrow.
fn sub<'a>(t: Tokens, title: &'a str, note: &'a str) -> El<'a> {
    let title = label(title, body(), t.ink).font(SANS_SEMIBOLD);
    let note = note_text(note, t.ink_faint);
    let content: El = if crate::system::touch() {
        column![title, note].spacing(tk::SPACE_XXS).into()
    } else {
        row![title, note]
            .spacing(tk::SPACE_MD)
            .align_y(Alignment::Center)
            .into()
    };
    container(content)
        .padding(Padding::ZERO.top(tk::SPACE_LG).bottom(tk::SPACE_SM))
        .into()
}

/// A note: caption text that wraps, inside a word too (a long path has no spaces), so that
/// it never runs out of its card.
fn note<'a>(s: impl iced::widget::text::IntoFragment<'a>, c: Color) -> iced::widget::Text<'a> {
    label(s, caption(), c).wrapping(iced::widget::text::Wrapping::WordOrGlyph)
}

/// A note with text from outside the app (a path, the system's error), safe to draw.
fn note_text_owned<'a>(s: String, c: Color) -> El<'a> {
    note(crate::data::shown(&s).into_owned(), c).into()
}

fn note_text<'a>(s: &'a str, c: Color) -> El<'a> {
    note(crate::data::shown(s), c).into()
}

/// A setting that is on or off: its name and what it does, the switch at the right.
fn switch_row<'a>(
    t: Tokens,
    name: &'a str,
    note: impl Into<String>,
    effect: String,
    on: bool,
    msg: impl Fn(bool) -> Message + 'a,
) -> El<'a> {
    let switch = ringed(
        t,
        switch_h() / 2.0,
        crate::switch::switch(t, on, switch_h(), msg),
    );
    // Read as the setting's name, on or off; a double-tap taps the switch itself.
    let switch = crate::a11y::switch(switch, name, on);
    container(
        row![
            {
                let mut c = column![
                    label(name, body(), t.ink),
                    note_text_owned(note.into(), t.ink_faint)
                ]
                .spacing(tk::SPACE_XXS)
                .width(Length::Fill);
                if !effect.is_empty() {
                    c = c.push(note_text_owned(effect, t.ink_muted));
                }
                c
            },
            switch,
        ]
        .spacing(tk::SPACE_XXL)
        .align_y(Alignment::Center),
    )
    .padding([tk::SPACE_MD, 0.0])
    .into()
}

/// Search in two keyboard layouts: the switch, and while it is on, the layouts to choose
/// two of. With fewer than two installed, the switch says how to get one.
fn layouts_rows(app: &App) -> El<'_> {
    let t = app.tokens;
    let installed = &app.keyboards.layouts;
    let note = if installed.len() < 2 {
        "Each search also runs as if typed on your other keyboard layout. Only one layout is \
         installed here: add one in the system's keyboard settings."
    } else {
        "Each search also runs as if typed on your other keyboard layout, so text typed on the \
         wrong one still finds your files. Filters typed on either layout always work."
    };
    let mut c = column![switch_row(
        t,
        "Search in two keyboard layouts",
        note,
        String::new(),
        app.keyboards.two_layouts,
        Message::SetTwoLayouts,
    )];
    if app.keyboards.two_layouts && installed.len() >= 2 {
        let chosen: Vec<&str> = app
            .keyboards
            .pair
            .iter()
            .flat_map(|p| p.layouts().iter().map(|l| l.id.as_str()))
            .collect();
        let mut r = row![].spacing(tk::SPACE_XS).align_y(Alignment::Center);
        for l in installed {
            r = r.push(quiet(
                t,
                cut_label(
                    t,
                    &l.name,
                    caption(),
                    t.ink,
                    false,
                    card_room(app) / 2.0,
                    Cut::End,
                    Position::Top,
                ),
                chosen.contains(&l.id.as_str()),
                Message::PickLayout(l.id.clone()),
            ));
        }
        // More layouts than fit on a line go on to the next.
        let r = container(
            r.wrap()
                .vertical_spacing(tk::SPACE_XS)
                .align_x(Alignment::End),
        )
        .width(Length::Fill)
        .align_x(Alignment::End);
        c = c.push(
            container(
                row![label("Layouts", body(), t.ink), r]
                    .spacing(tk::SPACE_LG)
                    .align_y(Alignment::Center),
            )
            .padding([tk::SPACE_MD, 0.0]),
        );
        if let Some(words) = layouts_words(app) {
            let words = note_text_owned(words, t.ink_muted);
            c = c.push(container(words).padding(Padding::ZERO.bottom(tk::SPACE_MD)));
        }
    }
    c.into()
}

/// Which two layouts searches use now, and, with more to choose from, which one the next
/// choice replaces, so that a click shows what it did and what the next one will do.
fn layouts_words(app: &App) -> Option<String> {
    let [a, b] = app.keyboards.pair.as_ref()?.layouts();
    let mut words = format!("Searching as {} and {}.", a.name, b.name);
    let next = app.layout_replaced_next();
    let out = [a, b].into_iter().find(|l| Some(&l.id) == next.as_ref());
    if let Some(out) = out.filter(|_| app.keyboards.layouts.len() > 2) {
        words.push_str(&format!(" Choosing another replaces {}.", out.name));
    }
    Some(words)
}

/// The Folders section: the places, nearest first under the one holding it, each marked Index
/// or Leave out; buttons that open the system's folder picker; and the network shares, each
/// left out until chosen, whole or by folders inside it.
fn folders(app: &App) -> El<'_> {
    let t = app.tokens;
    let s = &app.settings;
    let d = &s.draft;
    // The folder the engine starts the places from, so that its place is tagged Home.
    let home = oskit::dirs::home();
    let head = section(
        t,
        Section::Folders,
        "Search covers each folder marked Index and everything inside it, except what is \
         marked Leave out. The innermost choice wins.",
    );
    let mut places: Vec<El> = Vec::new();
    // A touch screen's paths wrap (below), so they take a line of their own at any width.
    let stacked = phone(app) || crate::system::touch();
    for (i, depth) in places::rows(&d.places) {
        let p = &d.places[i];
        let tag = if Some(&p.path) == home.as_ref() {
            "Home"
        } else if s.shares().iter().any(|sh| p.path.starts_with(&sh.path)) {
            "Share"
        } else {
            ""
        };
        let ink = if p.index { t.ink } else { t.ink_faint };
        let mode = container(crate::ease::pill(
            t,
            Some(if p.index { 0 } else { 1 }),
            vec![
                mode_button(t, "Index", p.index, Msg::Edit(Edit::PlaceIndex(i, true))),
                mode_button(
                    t,
                    "Leave out",
                    !p.index,
                    Msg::Edit(Edit::PlaceIndex(i, false)),
                ),
            ],
        ))
        .padding(RING)
        .style(crate::styles::segments(t));
        // Deep places stop moving in at a quarter of the row, which leaves the path room.
        let indent = Space::new().width((depth as f32 * INDENT).min(card_room(app) / 4.0));
        let gone = remove(t, Message::Settings(Msg::Edit(Edit::RemovePlace(i))));
        places.push(if stacked {
            // On a phone, and in a window as narrow, the path has the line to itself and the
            // choice goes under it.
            let words = places::path_words(&p.path);
            let (path, tag): (El, El) = if crate::system::touch() {
                // No pointer to show a cut path whole: it wraps.
                let words = crate::data::shown(&words).into_owned();
                let path =
                    label(words, body(), ink).wrapping(iced::widget::text::Wrapping::WordOrGlyph);
                (path.into(), label(tag, caption(), t.ink_faint).into())
            } else {
                let path = path_line(t, words, ink, tag.into(), t.ink_faint);
                (path, Space::new().into())
            };
            container(row![
                indent,
                column![
                    path,
                    row![mode, tag, hfill(), gone]
                        .spacing(tk::SPACE_MD)
                        .align_y(Alignment::Center),
                ]
                .spacing(tk::SPACE_XS),
            ])
            .padding([tk::SPACE_MD, 0.0])
            .into()
        } else {
            container(
                row![
                    indent,
                    mode,
                    path_line(t, places::path_words(&p.path), ink, tag.into(), t.ink_faint),
                    gone
                ]
                .spacing(tk::SPACE_LG)
                .align_y(Alignment::Center),
            )
            .height(setting_row())
            .align_y(Alignment::Center)
            .into()
        });
    }
    let start = home.clone().unwrap_or_default();
    let mut adds = column![container(
        row![
            secondary(
                t,
                label(
                    if crate::system::touch() {
                        "Index folders"
                    } else {
                        "Index folders…"
                    },
                    caption(),
                    t.ink,
                ),
                Message::Settings(Msg::Pick(start.clone(), true)),
            ),
            secondary(
                t,
                label(
                    if crate::system::touch() {
                        "Leave out folders"
                    } else {
                        "Leave out folders…"
                    },
                    caption(),
                    t.ink,
                ),
                Message::Settings(Msg::Pick(start, false)),
            ),
        ]
        .spacing(tk::SPACE_MD),
    )
    .padding([tk::SPACE_MD, 0.0])];
    if let Some(p) = &s.problem {
        adds = adds
            .push(container(note_text(p, t.danger)).padding(Padding::ZERO.bottom(tk::SPACE_MD)));
    }
    places.push(adds.into());

    let mut shares: Vec<El> = Vec::new();
    if s.shares().is_empty() {
        shares.push(
            container(note_text(
                if s.shares.is_none() {
                    "Looking for network shares\u{2026}"
                } else if cfg!(windows) {
                    "No network drives are mapped. To index a share, map it to a drive letter, or \
                 pick it with Index folders… by typing its \\\\server\\share path."
                } else {
                    "No network shares are mounted."
                },
                t.ink_faint,
            ))
            .padding([tk::SPACE_MD, 0.0])
            .into(),
        );
    }
    for sh in s.shares() {
        let state = places::share_state(&d.places, &sh.path);
        let (words, on) = match state {
            ShareState::Off => ("Not indexed".to_string(), false),
            ShareState::Whole => ("Indexed".to_string(), true),
            ShareState::Folders(1) => ("Only 1 folder".to_string(), true),
            ShareState::Folders(n) => (format!("Only {n} folders"), true),
        };
        let mut line = row![].spacing(tk::SPACE_LG).align_y(Alignment::Center);
        // A column for drive letters, where any share is mapped to one (Windows).
        if s.shares().iter().any(|x| x.drive.is_some()) {
            line = line.push(
                label(sh.drive.clone().unwrap_or_default(), caption(), t.ink_faint).width(DRIVE_W),
            );
        }
        line = line.push(path_line(
            t,
            sh.path.display().to_string(),
            t.ink,
            words,
            if on { t.spell } else { t.ink_faint },
        ));
        let whole = if state == ShareState::Whole {
            secondary(
                t,
                label("Stop indexing", caption(), t.ink),
                Message::Settings(Msg::Edit(Edit::StopShare(sh.path.clone()))),
            )
        } else {
            secondary(
                t,
                label("Index whole share", caption(), t.ink),
                Message::Settings(Msg::Edit(Edit::IndexShare(sh.path.clone()))),
            )
        };
        let choose = secondary(
            t,
            label("Choose folders…", caption(), t.ink),
            Message::Settings(Msg::Pick(sh.path.clone(), true)),
        );
        shares.push(if card_room(app) < SHARE_LINE {
            container(
                column![line, row![whole, choose].spacing(tk::SPACE_MD)].spacing(tk::SPACE_SM),
            )
            .padding([tk::SPACE_MD, 0.0])
            .into()
        } else {
            container(line.push(whole).push(choose))
                .height(setting_row())
                .align_y(Alignment::Center)
                .into()
        });
    }
    // Windows lists shares with our own client unless this is off; elsewhere the system's
    // client does, and there is nothing to choose.
    if cfg!(windows) {
        shares.push(switch_row(
            t,
            "Fast share listing",
            "Lists shares with Dizzy Spell's own network client, which needs fewer round trips per folder than Windows'. Turn it off if your company's security software flags it: Windows' own client then lists them, finding the same files.",
            String::new(),
            d.own_smb_client,
            |on| Message::Settings(Msg::Edit(Edit::OwnSmbClient(on))),
        ));
    }
    shares.push(switch_row(
        t,
        "Share listings with your other computers",
        "Computers that index the same share then take the list of its files from whichever read it last, instead of each reading the whole share. Turn it on at each of them. The list is kept in a hidden folder on the share, so anyone who can open the share can read the names of all the files you can see there.",
        String::new(),
        d.share_listings,
        |on| Message::Settings(Msg::Edit(Edit::ShareListings(on))),
    ));
    shares.push(
        column![
            rescan_row(t, card_room(app), d.share_rescan_hours),
            container(note_text(
                "Network shares don't report their changes, so they are checked again on this \
                 schedule, and only while you use them.",
                t.ink_faint,
            ))
            .padding(Padding::ZERO.bottom(tk::SPACE_MD)),
        ]
        .into(),
    );
    if !SHARES_HERE {
        return boxed(t, head, places);
    }
    column![
        boxed(t, head, places),
        sub(
            t,
            "Network shares",
            "Not indexed until you choose them, so a NAS you never search is never read.",
        ),
        card(t, shares),
    ]
    .into()
}

/// Whether the page offers network shares: not on Android, where the system mounts none
/// for apps (the app's own SMB client is not in yet).
const SHARES_HERE: bool = !cfg!(target_os = "android");

/// A path and, right after it, a word or two about it (`after`, may be empty), in the room
/// the row leaves: the word keeps its room and the path is cut to the rest.
fn path_line<'a>(t: Tokens, path: String, ink: Color, after: String, after_ink: Color) -> El<'a> {
    let after_w = if after.is_empty() {
        0.0
    } else {
        sans_width(&after, caption()) + tk::SPACE_LG
    };
    iced::widget::responsive(move |room| {
        let room = room.width - after_w;
        let path = cut_label(t, &path, body(), ink, false, room, Cut::Path, Position::Top);
        let after = (!after.is_empty()).then(|| label(after.clone(), caption(), after_ink).into());
        row![path]
            .extend(after)
            .spacing(tk::SPACE_LG)
            .align_y(Alignment::Center)
            .into()
    })
    .height(tk::line(body()))
    .into()
}

/// One half of a place's Index / Leave out control.
fn mode_button<'a>(t: Tokens, words: &'a str, on: bool, msg: Msg) -> El<'a> {
    let ink = if on { t.ink } else { t.ink_muted };
    let b = button(mid(label(words, caption(), ink)))
        .height(control() - 2.0 * RING)
        .padding([0.0, tk::SPACE_MD])
        .on_press(Message::Settings(msg))
        .segment_eased(t, on);
    ringed(t, tk::RADIUS_SM, b)
}

/// A row in a settings card that holds a control, not a switch with its words.
const SETTING_ROW: f32 = 40.0;

/// `SETTING_ROW`, or a finger's target where that is taller.
fn setting_row() -> f32 {
    SETTING_ROW.max(tk::sizes().target)
}
/// How far a place inside another is indented.
const INDENT: f32 = 24.0;
/// In less room than this, a share's buttons go under its path.
const SHARE_LINE: f32 = 560.0;
/// The drive letter's column in the share list.
const DRIVE_W: f32 = 24.0;

/// The share rescan choices, in hours (0 never), and their names.
const RESCAN_CHOICES: [(u32, &str); 4] = [
    (0, "Never"),
    (6, "Every 6 hours"),
    (24, "Daily"),
    (168, "Weekly"),
];

/// How often shares are read again: one of `RESCAN_CHOICES`, or a value set in the file,
/// shown as it is.
fn rescan_row<'a>(t: Tokens, room: f32, hours: u32) -> El<'a> {
    let own = (!RESCAN_CHOICES.iter().any(|&(h, _)| h == hours)).then(|| {
        (
            format!("Every {hours} hours"),
            true,
            Message::Settings(Msg::Edit(Edit::ShareRescan(hours))),
        )
    });
    let choices = own.into_iter().chain(RESCAN_CHOICES.map(|(h, name)| {
        (
            name.to_string(),
            h == hours,
            Message::Settings(Msg::Edit(Edit::ShareRescan(h))),
        )
    }));
    container(choice_row(t, "Read shares again", room, choices))
        .padding([tk::SPACE_MD, 0.0])
        .into()
}

/// A setting that takes one of a few values: its name on the left, the values at the right
/// as one segmented control (each value's words, whether it is the one picked, and what
/// picking it sends). In `room` too narrow for both, the name goes above the control; too
/// narrow for the control, the values become a list of radio buttons, a finger's height
/// each, as a phone's settings offer them.
fn choice_row<'a>(
    t: Tokens,
    name: &'a str,
    room: f32,
    choices: impl IntoIterator<Item = (String, bool, Message)>,
) -> El<'a> {
    let choices: Vec<(String, bool, Message)> = choices.into_iter().collect();
    let segments_w = 2.0 * RING
        + choices
            .iter()
            .map(|(w, _, _)| sans_width(w, caption()) + 2.0 * tk::SPACE_MD)
            .sum::<f32>();
    let name_w = sans_width(name, body()) + tk::SPACE_LG;
    let name_label = label(name, body(), t.ink);
    if segments_w > room {
        return column![container(name_label).padding(Padding::ZERO.bottom(tk::SPACE_XS))]
            .extend(
                choices
                    .into_iter()
                    .map(|(words, on, msg)| radio(t, words, on, msg)),
            )
            .into();
    }
    let mut picked = None;
    let options: Vec<El> = choices
        .into_iter()
        .enumerate()
        .map(|(i, (words, on, msg))| {
            if on {
                picked = Some(i);
            }
            let ink = if on { t.ink } else { t.ink_muted };
            let b = button(mid(label(words, caption(), ink)))
                // Inside the ring, so the whole control is `control()` high.
                .height(control() - 2.0 * RING)
                .padding([0.0, tk::SPACE_MD])
                .on_press(msg)
                .segment_eased(t, on);
            ringed(t, tk::RADIUS_SM, b)
        })
        .collect();
    let segments = container(crate::ease::pill(t, picked, options))
        .padding(RING)
        .style(crate::styles::segments(t));
    if name_w + segments_w > room {
        column![name_label, segments].spacing(tk::SPACE_SM).into()
    } else {
        row![name_label, hfill(), segments]
            .align_y(Alignment::Center)
            .into()
    }
}

/// One value of a choice listed as radio buttons (`choice_row` on a phone): the whole line
/// takes the tap.
fn radio<'a>(t: Tokens, words: String, on: bool, msg: Message) -> El<'a> {
    let b = button(
        row![
            icon(
                icons::radio(on, if on { t.spell } else { t.ink_muted }),
                RADIO
            ),
            label(words, body(), t.ink)
        ]
        .spacing(tk::SPACE_LG)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .height(tk::sizes().row)
    .padding([0.0, tk::SPACE_XS])
    .on_press(msg)
    .flat_eased(t, tk::RADIUS_SM, false);
    ringed(t, tk::RADIUS_SM, b)
}

/// A radio button's ring.
const RADIO: f32 = 20.0;

/// The widest a left-out name is shown.
const CHIP_NAME: f32 = 320.0;

/// A left-out name: the name, whole in a tooltip where it is cut, and a cross that removes it.
fn chip<'a>(t: Tokens, name: &str, room: f32, remove: Message) -> El<'a> {
    let mark = crate::bar::mark();
    let r = row![
        cut_label(
            t,
            name,
            caption(),
            t.ink,
            true,
            // Beside the cross, inside the button's padding.
            CHIP_NAME.min(room - 3.0 * tk::SPACE_MD - mark),
            Cut::Middle,
            Position::Top,
        ),
        icon(icons::cross(t.ink_muted), mark)
    ]
    .spacing(tk::SPACE_MD)
    .align_y(Alignment::Center);
    let b = button(mid(r))
        .height(control())
        .padding([0.0, tk::SPACE_MD])
        .on_press(remove)
        .secondary_eased(t, tk::RADIUS_SM);
    let b = crate::a11y::named(b, accesskit::Role::Button, format!("Remove {name}"));
    ringed(t, tk::RADIUS_SM, b)
}

fn remove<'a>(t: Tokens, msg: Message) -> El<'a> {
    let cross = if crate::system::touch() {
        icon_button_of(t, icons::cross(t.ink_muted), tk::SPACE_LG, msg)
    } else {
        quiet(t, icon(icons::cross(t.ink_muted), MARK), false, msg)
    };
    crate::a11y::named(cross, accesskit::Role::Button, "Remove")
}

/// A field that adds what is typed on Enter, with a quiet Add beside it.
fn add_field<'a>(
    t: Tokens,
    hint: &'a str,
    value: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
    add: Message,
) -> El<'a> {
    let field = text_input(hint, value)
        .on_input(on_input)
        .on_submit(add.clone())
        .size(body())
        .font(crate::sans())
        .padding([tk::SPACE_XS, tk::SPACE_MD])
        // A hint, fainter than the hotkey field's placeholder, which is the key in use.
        .style(move |_, status| crate::styles::hint_field(t, status));
    let field = crate::a11y::named(field, accesskit::Role::TextInput, hint);
    let field = crate::touch::text_field(field);
    let add_button: El = if value.trim().is_empty() {
        Space::new().width(0).into()
    } else {
        secondary(t, label("Add", caption(), t.ink), add)
    };
    container(
        row![
            // On a touch screen the field takes the line, so that Add keeps its room
            // beside it on a phone.
            container(field).width(if crate::system::touch() {
                Length::Fill
            } else {
                Length::Fixed(ADD_FIELD_W)
            }),
            add_button
        ]
        .spacing(tk::SPACE_MD)
        .align_y(Alignment::Center),
    )
    .padding([tk::SPACE_XS, 0.0])
    .into()
}

/// The one filled button: it starts work.
fn primary<'a>(t: Tokens, words: &'a str, msg: Message) -> El<'a> {
    let b = crate::view::primary(t, words, caption(), control(), msg);
    ringed(t, tk::RADIUS_SM, b)
}

/// `control`, reached with Tab and ringed while it has focus (`crate::focus`).
fn ringed<'a>(t: Tokens, radius: f32, control: impl Into<El<'a>>) -> El<'a> {
    crate::focus::ringed(radius, t.spell, control)
}

/// A quiet button as tall as the page's controls, reached with Tab.
fn quiet<'a>(t: Tokens, content: impl Into<El<'a>>, on: bool, msg: Message) -> El<'a> {
    let b = crate::view::quiet_at(t, content, on, msg, control());
    ringed(t, tk::RADIUS_SM, b)
}

/// A secondary button as tall as the page's controls, reached with Tab.
fn secondary<'a>(t: Tokens, content: impl Into<El<'a>>, msg: Message) -> El<'a> {
    let b = crate::view::secondary_at(t, content, msg, control());
    ringed(t, tk::RADIUS_SM, b)
}

/// A thin bar, `share` of it filled.
fn progress<'a>(t: Tokens, share: f32) -> El<'a> {
    let done = (share.clamp(0.0, 1.0) * PROGRESS_W).round();
    let round = PROGRESS_H / 2.0;
    container(
        container(Space::new().width(done).height(PROGRESS_H))
            .style(crate::styles::bar(t.busy, round)),
    )
    .width(PROGRESS_W)
    .height(PROGRESS_H)
    .style(crate::styles::bar(t.surface_sunken, round))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::*;
    use iced::advanced::layout::Limits;
    use iced::advanced::widget::Tree;
    use iced::Size;
    use std::path::PathBuf;

    fn rules() -> Rules {
        Rules {
            places: vec![engine::Place::index("/h")],
            ..Rules::default()
        }
    }

    #[test]
    fn a_new_layout_says_it_waits_for_the_next_start_until_it_is_in_use() {
        assert_eq!(pending_layout(Profile::Auto, Some(Profile::Auto)), None);
        assert_eq!(pending_layout(Profile::Tiny, None), None);
        let w = pending_layout(Profile::Tiny, Some(Profile::Full)).unwrap();
        assert!(
            w.contains("next time") && w.contains("Smallest") && w.contains("Fastest"),
            "{w}"
        );
    }

    #[test]
    fn a_hard_drive_asks_for_what_the_index_needs_and_warns_below_its_floor() {
        let mut need = HardDriveNeed {
            on: SlowDrive::HardDrive,
            full: 1000 << 20,
            floor: 600 << 20,
        };
        let on = |need: &HardDriveNeed, mb: Option<u64>, profile| {
            hard_drive_advice(
                need,
                MemorySettings {
                    limit: mb.map_or(MemoryLimit::Auto, |m| MemoryLimit::Bytes(m << 20)),
                    profile,
                },
            )
        };
        let at = |mb, profile| on(&need, mb, profile);
        let roomy = at(None, Profile::Auto);
        assert!(roomy.note.contains("hard drive"));
        assert_eq!((roomy.warning, roomy.ask), (None, None));
        assert_eq!(at(Some(2048), Profile::Auto).ask, None);
        let tight = at(Some(800), Profile::Auto);
        assert_eq!(tight.ask, Some(need.full));
        assert!(matches!(tight.warning, Some((ref w, false)) if w.contains("packed")));
        let below = at(Some(512), Profile::Packed);
        assert_eq!(below.ask, Some(need.full));
        assert!(matches!(below.warning, Some((ref w, true)) if w.contains("anyway")));
        let paged = at(None, Profile::RowsOnDisk);
        assert!(matches!(paged.warning, Some((_, true))));
        assert_eq!(paged.ask, None);
        assert!(matches!(
            at(Some(512), Profile::Full).warning,
            Some((_, false))
        ));
        // Rows are never read from a network drive, so there is nothing to warn of.
        need.on = SlowDrive::Network;
        let away = on(&need, None, Profile::RowsOnDisk);
        assert!(away.note.contains("network drive"));
        assert_eq!((away.warning, away.ask), (None, None));
    }

    #[test]
    fn each_settings_problem_is_answered_its_own_way() {
        let t = crate::tokens::LIGHT;
        let mut s = Settings::new(rules());
        s.engine_problem = Some(SettingsProblem::NotApplied(
            "the new attributes are not applied yet: x".into(),
        ));
        let (words, _) = problem_words(s.engine_problem.as_ref(), t).unwrap();
        assert!(words.starts_with("The new attributes"), "{words}");
        assert!(words.ends_with("Apply below to try again."), "{words}");
        assert!(
            s.update(Edit::Apply, 10).is_some(),
            "Apply retries with no change"
        );
        assert!(
            s.applying.as_ref().is_some_and(|a| a.rewalk),
            "and follows the walk it starts"
        );

        // An attribute this platform does not index is noted under its switch, and Apply
        // has nothing to do for it.
        let mut s = Settings::new(rules());
        s.engine_problem = Some(SettingsProblem::NotOnThisPlatform("owner".into()));
        assert!(problem_words(s.engine_problem.as_ref(), t).is_none());
        assert!(!s.needs_apply());
        assert_eq!(s.update(Edit::Apply, 10), None);
    }

    /// The settings screen's Folders section with places and shares (some chosen, some not),
    /// painted headless to `SHOT` (a PPM file; default /tmp/folders-settings.ppm). Run:
    /// `cargo test -p dizzy-ui --lib -- --ignored folders_settings_shot`.
    #[test]
    #[ignore]
    fn folders_settings_shot() {
        use iced::advanced::renderer::Style;
        use iced::advanced::Layout;
        use iced::{mouse, Rectangle};
        use std::path::PathBuf;
        let (width, height) = (900.0f32, 1700.0f32);
        let mut app = App::blank(engine::Engine::new(Vec::new()));
        let _ = app.update(Message::OpenSettings);
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        let share = |p: &str, d: Option<&str>| engine::Share {
            path: PathBuf::from(p),
            drive: d.map(str::to_string),
        };
        app.settings.shares = Some(vec![
            share("/mnt/backup", None),
            share("/mnt/media", None),
            share("/mnt/usb", None),
        ]);
        let places = vec![
            engine::Place::index(&home),
            engine::Place::leave_out(home.join("Downloads")),
            engine::Place::index(home.join("Downloads/Keep")),
            engine::Place::index("/mnt/media/Photos"),
            engine::Place::index("/mnt/media/Music"),
            engine::Place::index("/mnt/usb"),
        ];
        app.settings.current.places = places.clone();
        app.settings.draft.places = places;
        app.width = width;
        let mut r = renderer();
        let limits = Limits::new(Size::ZERO, Size::new(width, height));
        let mut el = view(&app);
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
        let out = std::env::var("SHOT").unwrap_or_else(|_| "/tmp/folders-settings.ppm".into());
        std::fs::write(out, ppm).unwrap();
    }

    /// The settings screen with the index on a hard drive and a limit below what it needs,
    /// painted headless to `SHOT` (a PPM file; default /tmp/hard-drive-settings.ppm). The
    /// need is set to the Windows-tree 20M figures (the test's own index is tiny). Run:
    /// `cargo test -p dizzy-ui --lib -- --ignored hard_drive_settings_shot`.
    #[test]
    #[ignore]
    fn hard_drive_settings_shot() {
        use iced::advanced::renderer::Style;
        use iced::advanced::Layout;
        use iced::{mouse, Rectangle};
        let (width, height) = (900.0f32, 3200.0f32);
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("root")).unwrap();
        std::fs::write(dir.join("root/report.txt"), "x").unwrap();
        let engine = engine::Engine::saved(vec![dir.join("root")], dir.join("index"));
        engine.pretend_slow_drive(Some(SlowDrive::HardDrive));
        engine.index_now();
        let mut app = App::blank(engine.clone());
        let _ = app.update(Message::OpenSettings);
        assert!(
            app.settings.hard_drive.is_some(),
            "the engine says hard drive"
        );
        let limit = std::env::var("SHOT_LIMIT_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok());
        app.settings.memory.limit = engine::MemoryLimit::Bytes(limit.unwrap_or(512) << 20);
        app.settings.hard_drive = Some(engine::HardDriveNeed {
            on: SlowDrive::HardDrive,
            full: 1_051 << 20,
            floor: 608 << 20,
        });
        app.width = width;
        let mut r = renderer();
        let limits = Limits::new(Size::ZERO, Size::new(width, height));
        let mut el = view(&app);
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
        let out = std::env::var("SHOT").unwrap_or_else(|_| "/tmp/hard-drive-settings.ppm".into());
        std::fs::write(out, ppm).unwrap();
        engine.shutdown();
    }

    /// The settings screen with every value it can show at its longest.
    fn stressed_settings(width: f32) -> App {
        let long = "Projektunterlagen_Kunde_Mustermann_GmbH_2024-2026_final_v3";
        let mut app = App::blank(engine::Engine::new(vec![
            PathBuf::from("/data/Photos and videos"),
            PathBuf::from(format!("/data/{long}")),
            PathBuf::from("/data/Work"),
        ]));
        let _ = app.update(Message::OpenSettings);
        app.width = width;
        app.hotkey.words = "Ctrl+Alt+Shift+Super+Backspace".into();
        app.hotkey.trouble = Some(format!("Another program holds it: /opt/{long}{long}/bin"));
        app.win_key = Some(crate::desk::WinKey {
            on: false,
            trouble: Some(format!("no hook: {long}{long}")),
        });
        app.start_at_login = Some(true);
        app.autostart_trouble = Some(format!(
            "permission denied: /home/ada/{long}/{long}.desktop"
        ));
        app.keyboards.two_layouts = true;
        app.keyboards.layouts = [
            "English (United States, International)",
            "Hebrew (Standard, 2018)",
            "Serbian (Cyrillic, Bosnia and Herzegovina)",
            "German (Switzerland)",
        ]
        .into_iter()
        .map(|n| engine::layout::Layout {
            id: n.into(),
            name: n.into(),
            short: String::new(),
            keys: Vec::new(),
        })
        .collect();
        let s = &mut app.settings;
        let share = |p: &str| engine::Share {
            path: p.into(),
            drive: Some("Z:".into()),
        };
        s.shares = Some(vec![
            share("/mnt/nas"),
            share(&format!("/mnt/{long}/{long}")),
        ]);
        let mut deep = PathBuf::from("/data");
        let mut places = vec![engine::Place::index(&deep)];
        for i in 0..8 {
            deep.push(if i % 2 == 0 { "Kunden" } else { long });
            places.push(engine::Place::index(&deep));
        }
        places.push(engine::Place::index(format!("/mnt/{long}/{long}/Photos")));
        s.draft.places = places.clone();
        s.current.places = places;
        s.draft.skip_names.push(format!("{long}{long}{long}.tmp"));
        s.current.skip_names = s.draft.skip_names.clone();
        s.report = Some(engine::WalkReport {
            skipped_by_name: s
                .draft
                .skip_names
                .iter()
                .map(|n| (n.clone(), 123_456))
                .collect(),
            ..Default::default()
        });
        s.problem = Some(format!("/data/{long}/{long}/{long} is not a folder"));
        s.engine_problem = Some(engine::SettingsProblem::Unreadable(format!(
            "cannot read /home/ada/.config/{long}/{long}/indexing.conf"
        )));
        s.memory_problem = Some(format!(
            "cannot write /home/ada/{long}/{long}/{long}/memory.conf"
        ));
        s.refused = Some(format!(
            "cannot write /home/ada/{long}/{long}/indexing.conf"
        ));
        s.index_folder_problem = Some(format!("/mnt/{long}/{long} cannot hold the index"));
        s.index_folder = Some(engine::IndexFolder {
            now: format!("/home/ada/{long}/{long}/{long}/index").into(),
            next: Some(format!("/mnt/{long}/{long}/{long}").into()),
            default: false,
            problem: Some(format!(
                "the index was not moved: /mnt/{long}/{long} is not there"
            )),
        });
        s.folder_problem = Some(format!("/home/ada/{long}/{long}: access is denied"));
        s.rebuild = Some(crate::settings::Rebuild::Failed(format!(
            "/data/{long}/{long} is out of reach"
        )));
        s.journals = vec![engine::JournalReach {
            drive: format!("/mnt/{long}/{long}").into(),
            volume: [0; 16],
            size: 0,
            per_day: None,
            wanted: 512 << 20,
        }];
        s.lengthening = Some(Asking::Failed(format!("/mnt/{long}/{long}: refused")));
        s.watch_room = Some(engine::WatchRoom {
            limit: 1_000_000_000,
            watched: 500_000_000,
            polled: 1_000_000_000,
            wanted: 4_000_000_000,
            share: 0.5,
        });
        s.raising = Some(Asking::Failed(format!("/etc/{long}/{long}: refused")));
        s.confirm_reset = true;
        s.inside = Some(stressed_inside(long));
        app.settings_unsaid.0 =
            Check::Failed(format!("GitHub could not be reached: {long}{long}."));
        app.status = Status::Ready {
            entries: 1,
            unsaved: None,
        };
        let s = &mut app.settings;
        let mb = 1_234_000_000;
        let mut m = engine::IndexMemory::default();
        (m.names, m.folders, m.rows, m.postings, m.changes) = (mb, mb, mb, mb, mb);
        s.index_memory = Some(m);
        app
    }

    /// Folders kept ready in every state that adds to their row.
    fn stressed_inside(long: &str) -> crate::inside::Page {
        use crate::inside::{Chosen, Doing, Folder, Found, Group, Model, Page, Report};
        use crate::inside::{Scans, LANGUAGES};
        let path = |n: usize| PathBuf::from(format!("/data/{long}/{long}/{n}"));
        let folder = |n: usize| Folder {
            on: n != 1,
            groups: Group::ALL.to_vec(),
            types: ["log", "markdown", "properties"].map(String::from).to_vec(),
            except: vec![path(n).join(long).join(long), path(n).join("Archive")],
            ..Folder::new(path(n))
        };
        let found = |n: usize| Found {
            path: path(n),
            files: 1_234_567,
            bytes: 123_456_789_000,
            ready: 1_034_567,
            scans: 123_456,
            scanned: 12_345,
            online: 100_000,
            unread: 12_345,
            unread_first: vec![path(n).join(long).join(format!("{long}{long}{long}.pdf"))],
            ..Found::default()
        };
        Page {
            chosen: Chosen {
                folders: (0..4).map(folder).collect(),
                scans: Scans {
                    on: true,
                    languages: LANGUAGES.iter().collect(),
                },
            },
            report: Report {
                folders: (0..4).map(found).collect(),
                bytes: 1_234_567_890,
                doing: Doing::Reading(Some(std::time::Duration::from_secs(100_000))),
                models: vec![
                    (&LANGUAGES[0], Model::Coming(1_234_567)),
                    (
                        &LANGUAGES[1],
                        Model::Failed(format!("curl: {long}{long}{long}")),
                    ),
                ],
                problem: Some(format!(
                    "They cannot be kept: /home/ada/{long}/{long} is full."
                )),
            },
            changing: Some(path(0)),
            naming: Some(path(0)),
            asking: vec![path(1)],
            shares: (0..4).map(path).collect(),
            type_field: ".proto".into(),
            problem: Some(format!("/data/{long}/{long} is not a folder in it.")),
            ..Page::default()
        }
    }

    /// However long its values and narrow its window, nothing in Settings is drawn past its
    /// card's padding: the strips just inside and just outside each card's right edge hold
    /// only the card's and the page's own colours.
    fn settings_keep_inside_their_cards(width: f32) {
        let height = 6000.0;
        let app = &mut stressed_settings(width);
        let rgba = painted(app, width, height);
        let nav = if app.narrow() { 0.0 } else { 184.0 };
        let margin = if width < 600.0 {
            tk::SPACE_LG
        } else {
            2.0 * tk::SPACE_XXL
        };
        let right = nav + margin + (width - nav - 2.0 * margin).min(640.0);
        let card = app.tokens.surface_raised.into_rgba8();
        let mut card_lines = 0;
        // Below the header, above the bar.
        for y in 60..(height as usize - 60) {
            let px = |x: usize| {
                let at = (y * width as usize + x) * 4;
                [rgba[at], rgba[at + 1], rgba[at + 2]]
            };
            // Headings and their notes, between the cards, may fill the column.
            let in_card = px((nav + margin) as usize + 6) == card[..3];
            card_lines += usize::from(in_card);
            let inside = in_card.then_some(right - tk::SPACE_XL + 3.0..right - 2.0);
            for strip in inside.into_iter().chain([right + 2.0..right + 10.0]) {
                let (from, to) = (strip.start as usize, strip.end as usize);
                // A card's rounded corners and rims shade a little; ink is far darker.
                let dark = (from..to)
                    .filter(|&x| px(x).iter().any(|&c| c < 0xa0))
                    .count();
                assert_eq!(dark, 0, "{width} wide: text in the margin at {from}, {y}");
            }
        }
        assert!(card_lines > 1000, "the cards were found: {card_lines}");
    }

    #[test]
    fn settings_keep_inside_their_cards_in_a_wide_window() {
        settings_keep_inside_their_cards(1100.0);
    }

    #[test]
    fn settings_keep_inside_their_cards_in_a_narrow_window() {
        settings_keep_inside_their_cards(620.0);
    }

    #[test]
    fn settings_keep_inside_their_cards_in_the_least_window() {
        settings_keep_inside_their_cards(480.0);
    }

    /// The settings screen at its longest, to `SHOT`, `SHOT_WIDTH` wide.
    #[test]
    #[ignore]
    fn stressed_settings_shot() {
        let width = std::env::var("SHOT_WIDTH").map_or(1100.0, |w| w.parse().unwrap());
        shot(
            &mut stressed_settings(width),
            width,
            6000.0,
            "/tmp/settings.ppm",
        );
    }
}
