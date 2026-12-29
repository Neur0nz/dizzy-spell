//! What can happen to a window.

use crate::*;

#[derive(Debug, Clone)]
pub enum Message {
    /// Several results that came apart, taken in one step: one view and one frame for all of
    /// them (`together`).
    Together(Vec<Message>),
    /// The bytes the saved index takes on disk, and what it needs of the memory limit on a
    /// hard drive, for Settings.
    IndexDisk(Option<u64>, Option<engine::HardDriveNeed>),
    /// The network shares there are, for Settings.
    SharesRead(Vec<engine::Share>),
    /// The keyboard layouts installed, for Settings and the other reading of a search.
    LayoutsRead(Vec<engine::layout::Layout>),
    /// A while has passed with the first rows still being read: look at how far they got.
    Tick,
    /// Time to read the app's own RAM, disk and CPU use again.
    SampleUsage,
    /// Time for the open status panel to read the engine's facts again.
    StatusRefresh,
    /// The entries beneath each place, counted for the status panel.
    /// `Err` where the count was lost; `None` in it without an index to count in.
    PlaceCounts(Result<Option<engine::PlaceCounts>, ()>),
    QueryChanged(String),
    /// Typed while no field had focus: it goes into the field that is open (`type_ahead`).
    TypeAhead(String),
    ClearQuery,
    /// Another app or the launcher asked for this search (`system::Ask`).
    Asked(system::Ask),
    /// Go back to the app that waits for a file (`App::pick`, by its id) with none chosen.
    GiveUpPick(i32),
    /// The query's clear button (touch screens and the disk space window): the words go, the
    /// filters stay, and the field keeps focus and the keyboard.
    ClearWords,
    AddFilter(Filter),
    RemoveFilter(Kind),
    /// All of them.
    ClearFilters,
    /// Backspace at the start of the query: take back the token before it.
    TakeBack,
    /// Replace the query with a saved filter's.
    ApplySaved(usize),
    /// Save the current filters and words under this name, replacing one of that name.
    SaveAs(String),
    RemoveSaved(usize),
    /// A click on a line of the first view.
    HomeClick(usize),
    /// A right-click on a line of the first view: highlight it and open the actions menu.
    HomeMenu(usize),
    /// The entry at this path of the first view, read from the disk (`None`: it is gone).
    HomeItem(PathBuf, Option<Box<Item>>),
    /// Open an entry from the history, by its path.
    OpenPath(PathBuf),
    /// Open an entry the other reading of the words found.
    OpenOther(PathBuf),
    /// The top hits of run `seq`.
    TopHits {
        seq: u64,
        hits: Vec<TopItem>,
    },
    /// The similar results of run `seq` (entries that match the words only loosely), for the
    /// section below the exact rows.
    Similar {
        seq: u64,
        items: Vec<Item>,
    },
    /// What the history suggests for the first view.
    Suggested(Vec<Opened>),
    /// Past searches from the history, for suggestions.
    Past(Vec<String>),
    /// → at the end of the query: write in the grey text.
    TakeGhost,
    /// A click on a suggestion in the line above the query.
    TakeChoice(usize),
    /// A click on a top hit; a second one soon after opens it.
    TopClick(usize),
    /// A right-click on a top hit: select it and open the actions menu.
    TopMenu(usize),
    /// A click on an entry of the folder previewed (a folder itself: `true`); a second one soon
    /// after opens it.
    ListedClick(PathBuf, bool),
    /// A right-click on one: open its menu.
    ListedMenu(PathBuf, bool),
    /// Change what the history keeps about the selected entry.
    Remember(Remember),
    /// A `Remember` was written, with a word for the status line if it needs one.
    Remembered(String),
    /// What the history holds about this entry, read for the actions menu as it opened.
    MenuUsage(PathBuf, Option<Box<UsedItem>>),
    Order(Order),
    /// A click on a column's title: order the results by it, or turn the order round where they
    /// are ordered by it already.
    SortBy(Column),
    /// The indexing speed of the walk in progress.
    Speed(Speed),
    Select(usize),
    /// A click on a row; a second one soon after on the same row opens it.
    Click(usize),
    /// A right-click on a row: select it and open the actions menu.
    RowMenu(usize),
    /// Show the other copies of the group at list row `i` under it, or hide them if they
    /// show (with copies merged, `App::merge_copies`).
    ToggleCopies(usize),
    /// The other copies of the group at row `at` of run `seq`, whose row had `path`, read to
    /// show under it; `again` for the open group's, read again for a re-run, which show only
    /// while it stays open (`results::List::refresh_copies`).
    Copies {
        seq: u64,
        at: usize,
        path: PathBuf,
        items: Vec<Item>,
        again: bool,
    },
    /// The right mouse button went down here, in the window, before the right-click it
    /// makes reaches what is under the pointer (`pointed`).
    RightPress(iced::Point),
    /// A first-view line's right-click menu has waited long enough for its entry
    /// (`MENU_WAIT`): open it with what there is.
    MenuWaited(usize),
    Move(i64),
    Key(Press),
    Open,
    Reveal,
    CopyPath,
    /// Copy the answer to the sum typed, or run the command.
    UseLead,
    /// Copy the answer or the command.
    CopyLead,
    /// Roll the dice of the query again.
    RollAgain,
    CopyName,
    /// One of the file manager's deeds on the selected entry, from the right-click menu:
    /// open with, copy the file, terminal, properties.
    Act(Action),
    Acted(Acted),
    /// Move the selected entry to the bin.
    ToBin,
    /// Ask, in the entry's menu, whether to delete the selected one for good.
    AskDelete,
    /// Yes to that: delete this one for good.
    Delete(Box<Row>),
    /// How moving this entry to the bin, or deleting it, went.
    TakenAway(Box<Row>, Taken),
    /// Time to say that the entry at this path is on its way to the bin, or being deleted for
    /// good, if it still is.
    StillGoing(PathBuf, bool),
    /// An open finished, with how it went.
    OpenDone(Acted),
    OpenMenu(MenuKind),
    CloseMenu,
    /// Turn the window's animations on or off (a setting, kept).
    SetAnimations(bool),
    /// A notice that leaves by itself has had its time (its `notice_seq`).
    NoticeGone(u64),
    /// The menu's entries were scrolled to this offset.
    MenuScrolled(f32),
    MenuQuery(String),
    /// Run the menu entry at this index of the narrowed entries.
    MenuRun(usize),
    /// Show a page of the open menu in place of its first entries.
    MenuPage(Page),
    /// Back from a page to those.
    MenuBack,
    /// The sheet that was put away has left the window.
    SheetGone,
    /// Have the index keep what this column shows, and show it then.
    IndexColumn(Column),
    /// A right-click on a column's title, or on the rest of the header.
    HeaderMenu(Option<Column>),
    /// A change to the results' table.
    Table(Change),
    /// The mouse took hold of a part of the results' table, at this point of it, or, while it
    /// has it, is this far from there (`App::drag`).
    TableGrab(Grip, iced::Point),
    TableDrag(iced::Vector),
    TogglePreview,
    /// A step of Android's back gesture: the preview page follows it (`backswipe`).
    BackSwipe(backswipe::Back),
    /// A preview read for selection `seq`.
    Preview(u64, Option<Arc<preview::Preview>>),
    /// The preview pane showed the last entry for as long as it may (hold `.0`) while the
    /// selected one's preview is read.
    PaneWaited(u64),
    /// The preview was scrolled to its end: read further, if the file goes on.
    PreviewMore,
    /// A text preview shows lines `.0..=.1` and nears the end of the window it holds, or a PDF
    /// shows those pages.
    PreviewLines(usize, usize),
    /// Show another sheet of the previewed workbook.
    PreviewSheet(usize),
    /// Copy what is selected of the previewed file's text.
    CopyText(crate::select::Selected),
    /// The find line of the preview pane.
    Find(finding::Msg),
    /// A link in a previewed document.
    OpenLink(String),
    /// The pointer pressed on the preview pane's edge, or, while pressed, is this far to the right
    /// of where it was.
    PaneGrab,
    PaneDrag(f32),
    SearchIn(PathBuf),
    /// Look inside the files of a folder, for words still to be typed.
    SearchFilesIn(PathBuf),
    ClearScope,
    /// Rows `offset..` of run `seq`, made ready to show off the interface thread; `asked`
    /// rows were asked for, so fewer means the run ends, unless `more`: a search inside files
    /// still reading, whose rows come as its files are read.
    Rows {
        seq: u64,
        offset: usize,
        items: Vec<Item>,
        asked: usize,
        more: bool,
    },
    /// The lines of the files of rows `offset..` of run `seq`, read as the rows are shown
    /// (`List::next_quotes`).
    Quotes {
        seq: u64,
        offset: usize,
        lines: Vec<Option<String>>,
    },
    /// The files known to hold the words, by the look for them of that number
    /// (`App::look_known`), and the first of their rows; none where nothing is known. And how
    /// long it took.
    Known {
        look: u64,
        took: Duration,
        found: Option<(Arc<engine::KnownInside>, Vec<Item>)>,
    },
    /// Time to look for them again after a change, where that look was the last
    /// (`App::follow_known`).
    FollowKnown(u64),
    /// The rows after those, once all are asked for: of what came as number `shown`.
    MoreKnown {
        shown: u64,
        offset: usize,
        items: Vec<Item>,
    },
    /// Lines of some of the files, by their places among them, and whether they are the last of
    /// those asked for.
    KnownLines {
        shown: u64,
        lines: Vec<(usize, String)>,
        last: bool,
    },
    /// Bring them into view.
    ShowKnown,
    /// What to offer after run `seq`, a slow search inside files (`App::look_slow`).
    Slow {
        seq: u64,
        offer: Option<inside::Slow>,
    },
    /// No such offer again while the app runs.
    NotNow,
    /// Keep a folder's files ready to search inside (`appcore::inside`), or no longer.
    KeepReady(PathBuf, bool),
    /// That folder, as the index has it, and whether it is on a share.
    KeepFolder(PathBuf, bool),
    /// Stop reading files for the search inside files shown; what it found stays.
    StopReading,
    /// Read the files of a search inside files that asked first (`ContentProgress::held`).
    ReadAnyway,
    /// Look for the words typed inside files.
    SearchInside,
    /// How many files that would read, for run `seq` (`App::look_inside`).
    Inside {
        seq: u64,
        files: Option<u64>,
    },
    Counts {
        seq: u64,
        counts: TypeCounts,
    },
    /// Run `seq`'s matches are kept (`Handle::keep`), or are too many to keep.
    Kept {
        seq: u64,
    },
    /// The count of run `seq` as far as it is known at once.
    QuickCount {
        seq: u64,
        count: engine::Count,
    },
    /// The first rows and the count of run `seq`'s reading that is not in the list.
    Side {
        seq: u64,
        items: Vec<Item>,
        count: u64,
    },
    /// Fill the list with the other reading of the query (Tab, or a click on it).
    SwapReading,
    /// Search in two keyboard layouts, or not.
    SetTwoLayouts(bool),
    /// Choose a layout for the pair: it replaces the one chosen longer ago.
    PickLayout(String),
    EngineChanged,
    /// The mouse wheel or touchpad over the results.
    Wheel(iced::mouse::ScrollDelta),
    /// The results' size on screen.
    ListSize(Size),
    /// The pointer came over the scrollbar's lane, or left it.
    BarOver(bool),
    /// The left button went down on the scrollbar's lane, at this height in it.
    BarPress(f32),
    /// The pointer dragging the scrollbar's thumb, at this height in the lane.
    BarDrag(f32),
    /// The button that dragged the thumb, the preview pane's edge or a part of the results' table
    /// came up.
    BarRelease,
    /// Put the first-start welcome away for good.
    DismissWelcome,
    /// Open the system's page that lets the app read the files (Android).
    AskFiles,
    /// Open Settings at one of its sections.
    OpenSettingsAt(settings::Section),
    /// A shortcut's button in Settings: wait for the next key combination for it, or stop.
    RecordHotkey(Option<desk::Shortcut>),
    /// The key combination pressed while recording, in words ("Ctrl+Shift+K").
    HotkeyPressed(String),
    OpenSettings,
    /// Open (true) or fold the Live panel's index details on a phone.
    LiveDetails(bool),
    CloseSettings,
    Settings(settings::Msg),
    Space(space::Msg),
    Procs(procs::Msg),
    /// The window's whole size, the room under the soft keyboard included.
    Resized(Size),
    /// The soft keyboard's height over the window's bottom (`softkeys`).
    Keyboard(f32),
    /// Whether the program starts at sign-in, and why the last change to that failed.
    StartsAtLogin(Option<bool>, Option<String>),
    /// What `dizzy init --install` or `--uninstall` said (`settings::shells`).
    ShellsSaid(String),
    /// For the shell, which takes it before any window does (`Shell::for_shell`).
    Shell(ForShell),
    Noop,
}

/// Which windows show what a message changed: those are built and drawn again
/// (`shell::Shell::update`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shows {
    #[default]
    Nowhere,
    /// The window that got it, with the results that are about to come (`App::results_are_quick`).
    Soon,
    /// The window that got it.
    Here,
    Everywhere,
}

impl Message {
    /// Where what this message changes may show, if it changes anything (`App::same`). For a new
    /// one, ask what other windows read of what it changes: the engine's settings and speed, the
    /// folders kept ready, and statics are one for all of them. What a window hands on to the
    /// others does not count: the shell does that, and draws them (`Shell::share_table`), or
    /// it comes to each as a message of its own, as what the history suggests does.
    ///
    /// Where that is wrong, a window beside this one shows what was until it is drawn for
    /// something else.
    pub(crate) fn shows(&self) -> Shows {
        use Message::*;
        match self {
            // The bottom bar and its panel.
            Speed(_)
            // The columns that can be chosen, and the menus that say which folders are kept.
            | IndexColumn(_) | KeepReady(..) | KeepFolder(..)
            // What a window finds of words typed on another layout, for each of them.
            | SetTwoLayouts(_) | PickLayout(_)
            | SetAnimations(_) | Settings(_) | Shell(_) => Shows::Everywhere,

            // What it holds is taken one by one.
            Together(_)
            // The query, and what the first view shows.
            | QueryChanged(_) | TypeAhead(_) | ClearQuery | ClearWords | Asked(_) | GiveUpPick(_)
            | AddFilter(_) | RemoveFilter(_) | ClearFilters | TakeBack | TakeGhost | TakeChoice(_)
            | SearchIn(_) | SearchFilesIn(_) | ClearScope | SwapReading
            | ApplySaved(_) | SaveAs(_) | RemoveSaved(_) | HomeClick(_) | HomeMenu(_)
            | HomeItem(..) | Suggested(_) | Past(_) | DismissWelcome | AskFiles
            // What a search brings.
            | Rows { .. } | TopHits { .. } | Similar { .. } | Copies { .. } | Quotes { .. }
            | Known { .. } | FollowKnown(_) | MoreKnown { .. } | KnownLines { .. } | Slow { .. } | Inside { .. }
            | Counts { .. } | Kept { .. } | QuickCount { .. } | Side { .. } | Tick
            | EngineChanged | NotNow | StopReading | ReadAnyway | SearchInside
            // The results, and what is done with them.
            | Order(_) | SortBy(_) | Select(_) | Click(_) | TopClick(_) | RowMenu(_) | TopMenu(_)
            | ListedClick(..) | ListedMenu(..) | ToggleCopies(_) | ShowKnown | Move(_) | Key(_) | RightPress(_) | MenuWaited(_)
            | Wheel(_) | ListSize(_) | BarOver(_) | BarPress(_) | BarDrag(_) | BarRelease
            | Table(_) | TableGrab(..) | TableDrag(_) | PaneGrab | PaneDrag(_)
            | Open | OpenPath(_) | OpenOther(_) | Reveal | CopyPath | CopyName | Act(_)
            | UseLead | CopyLead | RollAgain
            | Acted(_) | OpenDone(_) | ToBin | AskDelete | Delete(_) | TakenAway(..) | StillGoing(..)
            | Remember(_) | Remembered(_)
            // The menus and the notice.
            | OpenMenu(_) | CloseMenu | HeaderMenu(_) | MenuUsage(..) | MenuScrolled(_)
            | MenuQuery(_) | MenuRun(_) | MenuPage(_) | MenuBack | SheetGone
            | NoticeGone(_)
            // The preview.
            | TogglePreview | BackSwipe(_) | Preview(..) | PaneWaited(_) | PreviewMore | PreviewLines(..)
            | PreviewSheet(_) | CopyText(_) | Find(_) | OpenLink(_)
            // Settings, but for what is set there, and the status panel.
            | OpenSettings | OpenSettingsAt(_) | CloseSettings
            | IndexDisk(..) | SharesRead(_) | LayoutsRead(_) | RecordHotkey(_)
            | HotkeyPressed(_) | StartsAtLogin(..) | ShellsSaid(_) | LiveDetails(_)
            | SampleUsage | StatusRefresh | PlaceCounts(_)
            | Space(_) | Procs(_) | Resized(_) | Keyboard(_) | Noop => Shows::Here,
        }
    }
}

/// A change to the results' table (`App::change`), made to what the window shows: the columns
/// there is room for, as wide as they are laid out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    /// Show the column, or no longer.
    Toggle(Column),
    /// The same of a column that shows, from its own menu, which goes with it.
    Hide(Column),
    /// Show the column once the index has what it needs, which was just asked for.
    Show(Column),
    /// As wide as its widest value on screen.
    Fit(Column),
    /// A step wider, or narrower.
    Nudge { column: Column, wider: bool },
    /// So many places to the right, or, under 0, to the left.
    Move(Column, isize),
    /// Rows this high.
    Rows(f32),
    /// A touch screen's rows, high for photos or no longer.
    Large(bool),
    /// Show this window's header, or no longer.
    Header,
    /// The table as it was before any change.
    Reset,
}

/// A part of the results' table that the mouse can drag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Grip {
    /// The line after the cells of the column at this place, of those that show.
    Divider(usize),
    Title(Column),
    /// The bottom edge of a row, which is this high.
    Row(RowAt, f32),
}

/// A row drawn in the results' table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowAt {
    /// A row of the list.
    List(usize),
    /// A top hit.
    Top(usize),
    /// One of the other reading's (`Other`).
    Other(usize),
}

impl Change {
    /// Whether the menu it is chosen in stays open for the next: the ones that go a step at a
    /// time, and those whose lines show how things are.
    pub(crate) fn keeps_menu(self) -> bool {
        !matches!(self, Change::Hide(_) | Change::Fit(_) | Change::Reset)
    }
}

/// What a window asks of the shell, which holds every window.
#[derive(Debug, Clone)]
pub enum ForShell {
    /// The window was asked to close.
    Quit,
    /// The other theme, light or dark.
    ToggleTheme,
    /// The theme chosen in Settings: light, dark, or `None` to follow the system.
    ChooseTheme(Option<bool>),
    /// Settings: the colours, accent, pure black and more contrast.
    ChooseLook(appcore::themes::Look),
    /// From the summon window: open the full window with this search in it, and put the
    /// summon window away.
    OpenFull,
    /// Open the disk space window, at this folder if there is one, with only what this search
    /// matches weighed.
    OpenSpace(Option<PathBuf>, String),
    /// From the summon window, which is put away, or the disk space window: this is for the full
    /// window, which opens or comes forward.
    InFull(Box<Message>),
    /// Make these words ("Alt+Space") that hotkey, or none, and keep them; then fill
    /// `App::hotkey` and `App::programs_hotkey` in.
    SetHotkey(desk::Shortcut, Option<String>),
    /// Have the Windows key alone summon the search too, or no longer, and keep that; then fill
    /// `App::win_key` in.
    SetWinKey(bool),
    /// Answer with `procs::Msg::Seen` whether the window is there to be seen: not minimized.
    Seen(u64),
    /// Apply the update that is waiting, and start again.
    RestartToUpdate,
    /// Start again and try the graphics card that failed.
    TryGraphics,
}
