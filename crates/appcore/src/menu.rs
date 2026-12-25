//! The menus that open over the window: which is open, what is typed in it, and its lines.

use engine::{FileType, TypeCounts, UsedItem};

use crate::actions::Remember;
use crate::columns::Column;
use crate::filters::{Filter, Kind};
use crate::type_name;

/// The menus that open over the window. Each lists entries; the keyboard moves through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    /// What can be done with one entry, each with its keys: from a right-click or a long press on
    /// it, Shift+F10 or the Menu key.
    Item,
    /// What the window itself does, whatever is selected (Ctrl+K, or the bottom bar's Actions).
    Actions,
    /// The filters, from the Filter button at the end of the query line.
    Filter,
    /// The order of results, from the bottom bar.
    Order,
    /// Name the current filters to save them (Ctrl+S, or the Filter menu).
    Save,
    /// The status panel, from the bottom bar's status (`status`): what is indexed where and
    /// how fresh, how the index is held, and while a walk runs, how it goes and its speed.
    Status,
    /// The table of results: which columns it shows, how high its rows are and whether its
    /// header shows. From the button over the rows' icons, the Order menu or Ctrl+K. On a phone it
    /// is the Fields sheet.
    Columns,
    /// What can be done with one column, from a right-click on its title.
    Title(Column),
}

/// What a menu shows in place of its first entries, with a way back to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// In the Filter menu, the choices of one kind of filter.
    Filter(Kind),
    /// In the Columns menu, what a right-click on this column's title offers.
    Title(Column),
    /// In the Columns menu, the heights the rows can have.
    RowHeight,
    /// In the Columns menu, the columns that the index does not keep yet, one of them unfolded
    /// or none: what it is for and what it takes, and the line that indexes it.
    Index(Option<Column>),
}

/// The open menu.
#[derive(Debug, Clone)]
pub struct Menu {
    pub kind: MenuKind,
    /// What is typed in the menu's own field, narrowing its entries.
    pub query: String,
    /// The highlighted entry, an index into the narrowed entries.
    pub at: usize,
    /// The page that shows; none shows the menu's first entries (in the Filter menu each kind
    /// with its current value, in the Columns menu each column).
    pub page: Option<Page>,
    /// In the Columns menu, the columns it lists in the order they had as it opened: one just
    /// ticked moves in the table, and its line stays under the pointer.
    pub columns: Vec<Column>,
    /// How far the menu's entries are scrolled, when they are taller than the window allows.
    pub scroll: f32,
    /// Where the pointer was when a right-click opened the menu: it opens there, like the
    /// system's own menus, without a search field. The table's menus have
    /// one however they opened, on the header's lower edge, but on a phone, which has no header.
    /// None for menus that open from their button or keys, which keep their place and
    /// search field.
    pub anchor: Option<Anchor>,
}

/// A point in the window, in logical pixels from its top left.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Anchor {
    pub x: f32,
    pub y: f32,
}

/// Where a menu of `size` (width, height) opened at `at` goes in a window of `window` size,
/// kept `margin` from its edges: its top left corner at the point, or, where it would run
/// past the right or bottom edge, its right or bottom edge at the point instead (as the
/// system's menus open up and to the left near a corner). A menu bigger than the window
/// keeps to its top left margin.
pub fn place(at: Anchor, size: (f32, f32), window: (f32, f32), margin: f32) -> Anchor {
    let axis = |p: f32, len: f32, room: f32| {
        let p = p.clamp(0.0, room);
        let start = if p + len > room - margin { p - len } else { p };
        start.min(room - margin - len).max(margin)
    };
    Anchor {
        x: axis(at.x, size.0, window.0),
        y: axis(at.y, size.1, window.1),
    }
}

/// The small pictures beside menu entries, named for what they show; each window draws its
/// own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Glyph {
    /// Open: a box with an arrow out of it.
    Open,
    /// Run as administrator: a shield.
    Admin,
    /// Show in folder: a folder.
    Folder,
    /// Search inside: the magnifier.
    Search,
    /// Keep a folder's files ready to search inside: a page under a glass.
    LookInside,
    /// Copy path: two sheets.
    Copy,
    /// Copy name: a letter.
    Text,
    /// Always first for these words: a pin.
    Pin,
    /// Stop pinning: a pin struck through.
    Unpin,
    /// Pin to, or off, the first view: a house.
    Home,
    /// Never suggest: an eye struck through.
    Hide,
    /// Suggest again: an eye.
    Show,
    /// Forget its history: a clock turning back.
    Forget,
    /// Show or hide the preview pane: a window with a pane at its side.
    Preview,
    /// Dark theme: a moon.
    Dark,
    /// Light theme: a sun.
    Light,
    /// The Filter menu: a funnel.
    Filter,
    /// An order of the results: lines, each shorter than the one above.
    Order,
    /// Settings: sliders.
    Settings,
    /// Open the full window: a window.
    Window,
    /// Open with: a grid of apps.
    OpenWith,
    /// Copy the file itself: a page with a folded corner.
    CopyFile,
    /// Open a terminal: a prompt.
    Terminal,
    /// Properties: an i in a circle.
    Properties,
    /// Move to the Recycle Bin or Trash: a bin.
    Trash,
    /// More options: three dots.
    More,
    /// Share: three joined dots.
    Share,
    /// Cancel, keep it as it is: a cross.
    Cancel,
    /// Disk space: boxes of several sizes.
    Space,
    /// The table's columns: a frame in three columns.
    Columns,
    /// The height of the rows: an arrow up and down.
    RowHeight,
    /// As it was at first: an arrow going round.
    Reset,
    /// The running programs: a processor.
    Programs,
    /// Close a program: a window with a cross.
    Close,
    /// Force kill: a cross in a sign that says stop.
    Kill,
}

/// What a menu's entries are listed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Open,
    Copy,
    File,
    Delete,
    More,
    /// The question before a file is deleted for good.
    DeleteForGood,
    /// What ends a running program, and the questions before one is ended without being asked,
    /// or several are closed at once.
    Program,
    ForceKill,
    CloseSure,
    /// What the history keeps of an entry.
    Suggestions,
    Window,
    View,
    CleanUp,
    Settings,
    FilterBy,
    /// The choices of one kind of filter.
    Choices(Kind),
    /// A filter as typed in the menu's field.
    Add,
    Saved,
    Save,
    Replace,
    Remove,
    Speed,
    Order,
    /// The orders by the columns that show, past the three asked for most.
    OrderBy,
    /// The way back from a page of the Columns menu.
    Back,
    /// The table's columns, ticked or not.
    Columns,
    /// The two heights of a touch screen's rows.
    Height,
    /// What else there is to the table: its rows' height, its header, and as it was at first.
    Table,
    RowHeight,
    /// The columns that the index does not keep yet.
    NeedIndex,
    /// How wide a column is, and where it stands.
    Width,
    Place,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Open => "Open",
            Group::Copy => "Copy",
            Group::File => "File",
            Group::Delete => "Delete",
            Group::More => "More",
            Group::DeleteForGood => "Delete for good",
            Group::Program => "Program",
            Group::ForceKill => "Force kill",
            Group::CloseSure => "Close",
            Group::Suggestions => "Suggestions",
            Group::Window => "Window",
            Group::View => "View",
            Group::CleanUp => "Clean up",
            Group::Settings => "Settings",
            Group::FilterBy => "Filter by",
            Group::Choices(kind) => kind.name(),
            Group::Add => "Add",
            Group::Saved => "Saved",
            Group::Save => "Save",
            Group::Replace => "Replace",
            Group::Remove => "Remove",
            Group::Speed => "Indexing speed",
            Group::Order => "Order",
            Group::OrderBy => "Order by",
            Group::Back => "Back",
            Group::Columns => "Columns",
            Group::Height => "Height",
            Group::Table => "Table",
            Group::RowHeight => "Row height",
            Group::NeedIndex => "Need indexing",
            Group::Width => "Width",
            Group::Place => "Place",
        }
    }
}

/// One line of a menu; `msg` is what choosing it does, in the window's own terms.
#[derive(Debug, Clone)]
pub struct Entry<M> {
    pub group: Group,
    pub name: String,
    /// The keys that do the same from anywhere, as written beside the entry.
    pub keys: &'static str,
    /// A count or value shown at the end of the line.
    pub note: String,
    /// Whether this is the current choice.
    pub on: bool,
    /// For a line that is ticked or not, on its own and not one choice of several: whether it
    /// is.
    pub tick: Option<bool>,
    /// Choosing it would change nothing now. It keeps its place, greyed, so that the lines
    /// under the pointer stay where they are.
    pub off: bool,
    /// For a line that unfolds the next one below it: whether it has.
    pub open: Option<bool>,
    /// Words over the line, for one whose name does not say enough: what it is for and what it
    /// takes. The line then has an edge of its own, as a button has.
    pub about: String,
    pub msg: M,
    /// The picture before the name, if the entry has one.
    pub glyph: Option<Glyph>,
}

impl<M> Entry<M> {
    pub fn new(group: Group, name: impl Into<String>, msg: M) -> Self {
        Entry {
            group,
            name: name.into(),
            keys: "",
            note: String::new(),
            on: false,
            tick: None,
            off: false,
            open: None,
            about: String::new(),
            msg,
            glyph: None,
        }
    }

    pub fn keys(self, keys: &'static str) -> Self {
        Entry { keys, ..self }
    }

    pub fn note(self, note: impl Into<String>) -> Self {
        Entry {
            note: note.into(),
            ..self
        }
    }

    pub fn on(self, on: bool) -> Self {
        Entry { on, ..self }
    }

    pub fn tick(self, on: bool) -> Self {
        let tick = Some(on);
        Entry { tick, ..self }
    }

    pub fn off(self, off: bool) -> Self {
        Entry { off, ..self }
    }

    pub fn open(self, open: bool) -> Self {
        let open = Some(open);
        Entry { open, ..self }
    }

    pub fn about(self, about: impl Into<String>) -> Self {
        Entry {
            about: about.into(),
            ..self
        }
    }

    /// The entry with `g` before its name.
    pub fn with(mut self, g: Glyph) -> Self {
        self.glyph = Some(g);
        self
    }

    /// The entry with `f` of what choosing it does in its place.
    pub fn map<N>(self, f: impl FnOnce(M) -> N) -> Entry<N> {
        Entry {
            group: self.group,
            name: self.name,
            keys: self.keys,
            note: self.note,
            on: self.on,
            tick: self.tick,
            off: self.off,
            open: self.open,
            about: self.about,
            msg: f(self.msg),
            glyph: self.glyph,
        }
    }

    /// Whether the line stays when `q` (lowercased) is typed in the menu's field: it is in
    /// the entry's name or its group, or nothing is typed.
    pub fn matches(&self, q: &str) -> bool {
        q.is_empty()
            || self.name.to_lowercase().contains(q)
            || self.group.title().to_lowercase().contains(q)
    }
}

/// The entries of an entry's menu that change what the history keeps about it, of which it
/// holds `used`. `words` are those typed, as the history keeps them (`engine::key_of_text`);
/// none in the first view.
pub fn history_entries(used: Option<&UsedItem>, words: Option<&str>) -> Vec<Entry<Remember>> {
    let mut v = Vec::new();
    let mut push = |name: String, r: Remember, glyph: Glyph| {
        v.push(Entry::new(Group::Suggestions, name, r).with(glyph))
    };
    if let Some(key) = words {
        let pinned = used.is_some_and(|u| u.pins.iter().any(|p| p == key));
        let name = if pinned {
            format!("Unpin from \u{201c}{key}\u{201d}")
        } else {
            format!("Always first for \u{201c}{key}\u{201d}")
        };
        let glyph = if pinned { Glyph::Unpin } else { Glyph::Pin };
        push(name, Remember::PinText(key.into(), !pinned), glyph);
    }
    let home = used.is_some_and(|u| u.home);
    let name = if home {
        "Unpin from the first view"
    } else {
        "Pin to the first view"
    };
    push(name.into(), Remember::Home(!home), Glyph::Home);
    let lowered = used.is_some_and(|u| u.lowered);
    let name = if lowered {
        "Suggest it again"
    } else {
        "Never suggest it"
    };
    let glyph = if lowered { Glyph::Show } else { Glyph::Hide };
    push(name.into(), Remember::Lower(!lowered), glyph);
    // Always offered, history or not (forgetting none does nothing): the menu keeps its
    // height when the history is read after it opened, so nothing moves under the pointer.
    push("Forget its history".into(), Remember::Forget, Glyph::Forget);
    v
}

/// The choices of one kind of filter, the first of them "any", with `filters` in use and
/// `counts` beside the types once known: the filter each sets, or none.
pub fn filter_choices(
    page: Kind,
    filters: &[Filter],
    counts: Option<&TypeCounts>,
) -> Vec<Entry<Option<Filter>>> {
    let group = Group::Choices(page);
    let current = filters.iter().find(|f| f.kind == page);
    let entry = |name: &str, note: String, word: &str| -> Option<Entry<Option<Filter>>> {
        let f = Filter::parse(word)?;
        let on = current.is_some_and(|c| c.word.eq_ignore_ascii_case(word));
        Some(Entry::new(group, name, Some(f)).note(note).on(on))
    };
    let any = |name| Entry::new(group, name, None).on(current.is_none());
    let mut v = Vec::new();
    match page {
        Kind::Type => {
            let count = |n: Option<u64>| n.map(crate::group).unwrap_or_default();
            v.push(any("Any type").note(count(counts.map(|c| c.all))));
            for t in FileType::ALL {
                v.extend(entry(
                    type_name(t),
                    count(counts.map(|c| c.get(t))),
                    &format!("type:{}", t.word()),
                ));
            }
            // Not a tab, so not counted: the system's apps and app-like files.
            v.extend(entry(type_name(FileType::Apps), String::new(), "type:app"));
        }
        Kind::Modified => {
            let year = chrono::Datelike::year(&chrono::Local::now());
            v.push(any("Any time"));
            v.extend(entry("Today", String::new(), "dm:today"));
            v.extend(entry("Last 7 days", String::new(), "dm:7d"));
            v.extend(entry("Last 30 days", String::new(), "dm:30d"));
            v.extend(entry("This year", String::new(), &format!("dm:{year}")));
        }
        Kind::Size => {
            v.push(any("Any size"));
            v.extend(entry("Over 1 MB", String::new(), "size:>1mb"));
            v.extend(entry("Over 100 MB", String::new(), "size:>100mb"));
            v.extend(entry("Over 1 GB", String::new(), "size:>1gb"));
            v.extend(entry("Under 10 KB", String::new(), "size:<10kb"));
        }
        Kind::Only => {
            v.push(any("Files and folders"));
            v.extend(entry("Only files", String::new(), "file:"));
            v.extend(entry("Only folders", String::new(), "folder:"));
        }
        Kind::Ext => {
            v.push(any("Any extension"));
            for ext in ["pdf", "docx", "xlsx", "md", "txt", "png", "jpg", "zip"] {
                v.extend(entry(
                    &format!(".{ext}"),
                    String::new(),
                    &format!("ext:{ext}"),
                ));
            }
        }
        Kind::Inside => {
            v.push(any("Names"));
            v.extend(entry("Inside files", String::new(), "content:"));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_matches_its_name_or_group_without_case() {
        let e = Entry::new(Group::Order, "Newest", ());
        assert!(e.matches("") && e.matches("new") && e.matches("ord"));
        assert!(!e.matches("large"));
    }

    #[test]
    fn the_history_s_entries_say_what_choosing_them_changes() {
        let names = |used: Option<&UsedItem>, words| -> Vec<String> {
            let all = history_entries(used, words).into_iter();
            all.map(|e| e.name).collect()
        };
        assert_eq!(
            names(None, Some("rep")),
            [
                "Always first for \u{201c}rep\u{201d}",
                "Pin to the first view",
                "Never suggest it",
                "Forget its history"
            ]
        );
        let engine = engine::Engine::new(Vec::new());
        let p = std::path::Path::new("/r/report.txt");
        engine.pin_for_text(p, "rep", true);
        engine.pin_home(p, true);
        engine.lower(p, true);
        let used = engine.used_item(p).unwrap();
        let all = history_entries(Some(&used), Some("rep"));
        assert_eq!(all[0].msg, Remember::PinText("rep".into(), false));
        assert_eq!(all[1].msg, Remember::Home(false));
        assert_eq!(all[2].msg, Remember::Lower(false));
        assert_eq!(names(Some(&used), None).len(), 3, "no words to pin it to");
    }

    #[test]
    fn a_filter_s_choices_mark_the_one_in_use() {
        let on = |filters: &[Filter]| -> Vec<String> {
            let all = filter_choices(Kind::Size, filters, None).into_iter();
            all.filter(|e| e.on).map(|e| e.name).collect()
        };
        assert_eq!(on(&[]), ["Any size"]);
        assert_eq!(on(&[Filter::parse("size:>1gb").unwrap()]), ["Over 1 GB"]);
        let any = &filter_choices(Kind::Ext, &[], None)[0];
        assert!(any.msg.is_none(), "choosing any takes the filter away");
        let counts = TypeCounts {
            all: 2_345,
            ..TypeCounts::default()
        };
        assert_eq!(
            filter_choices(Kind::Type, &[], Some(&counts))[0].note,
            "2,345"
        );
    }

    const WIN: (f32, f32) = (800.0, 600.0);
    const AT: fn(f32, f32) -> Anchor = |x, y| Anchor { x, y };

    #[test]
    fn a_menu_opens_at_the_pointer_when_it_fits() {
        assert_eq!(
            place(AT(100.0, 120.0), (260.0, 200.0), WIN, 8.0),
            AT(100.0, 120.0)
        );
    }

    #[test]
    fn near_the_right_or_bottom_edge_it_opens_left_or_up() {
        // Right edge: its right side at the pointer.
        assert_eq!(
            place(AT(700.0, 50.0), (260.0, 200.0), WIN, 8.0),
            AT(440.0, 50.0)
        );
        // Bottom edge: its bottom at the pointer.
        assert_eq!(
            place(AT(50.0, 500.0), (260.0, 200.0), WIN, 8.0),
            AT(50.0, 300.0)
        );
        // Both, in the corner.
        assert_eq!(
            place(AT(790.0, 590.0), (260.0, 200.0), WIN, 8.0),
            AT(530.0, 390.0)
        );
    }

    #[test]
    fn it_stays_inside_the_window() {
        // Too tall to open up or down from the middle: it keeps to the margin.
        let p = place(AT(10.0, 300.0), (260.0, 500.0), WIN, 8.0);
        assert_eq!(p, AT(10.0, 8.0));
        // Bigger than the window: its top left margin.
        assert_eq!(
            place(AT(400.0, 300.0), (900.0, 700.0), WIN, 8.0),
            AT(8.0, 8.0)
        );
        // A point outside the window (a stale one) still lands inside.
        let p = place(AT(-50.0, 9_000.0), (260.0, 200.0), WIN, 8.0);
        assert!(p.x >= 8.0 && p.y + 200.0 <= 592.0, "{p:?}");
    }
}
