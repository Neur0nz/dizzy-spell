//! What a search shows besides its rows: the order, the top hits, and the query read on the
//! other keyboard layout.

use std::path::PathBuf;

use engine::layout::Reading;
use engine::{Engine, FileType, Handle, Row, Sort, Why};

use crate::columns::Column;
use crate::data::Item;

/// Top hits shown above the results at most.
pub const TOP_HITS: usize = 5;
/// Apps listed for `type:app`, above the app-like files of the index.
const APPS_LISTED: usize = 8;

/// The order of the results: by a column, and which way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub column: Column,
    pub descending: bool,
}

impl Order {
    /// The order every window starts in, and the only one that shows top hits.
    pub const NEWEST: Order = Order::by(Column::Modified);
    pub const LARGEST: Order = Order::by(Column::Size);
    pub const A_TO_Z: Order = Order::by(Column::Name);

    /// By `column`, the way that is asked for first: the newest dates, the largest sizes, names
    /// from A.
    pub const fn by(column: Column) -> Order {
        Order {
            column,
            descending: column.facts().descending,
        }
    }

    /// The order `sort` asks for: by the column whose sort it is.
    pub fn of(sort: Sort) -> Order {
        let column = Column::ALL.into_iter().find(|c| c.facts().sort == sort.by);
        Order {
            column: column.unwrap_or(Column::Name),
            descending: sort.descending,
        }
    }

    /// The orders a menu offers while this one is in use, each the way it is asked for first:
    /// the three asked for most, by the other columns `shown`, and by this one's, so that the
    /// menu always marks the column the results are ordered by.
    pub fn offered(self, shown: impl IntoIterator<Item = Column>) -> Vec<Order> {
        let mut all = vec![Order::NEWEST, Order::LARGEST, Order::A_TO_Z];
        for order in shown.into_iter().chain([self.column]).map(Order::by) {
            if !all.contains(&order) {
                all.push(order);
            }
        }
        all
    }

    /// The order the other way round.
    pub fn reversed(self) -> Order {
        Order {
            descending: !self.descending,
            ..self
        }
    }

    /// The order after a click on `column`'s title: by it, or, where it is by it already, the
    /// other way round.
    pub fn clicked(self, column: Column) -> Order {
        if self.column == column {
            self.reversed()
        } else {
            Order::by(column)
        }
    }

    /// The order's name, short and on its own: "Newest", "By type, reversed".
    pub fn label(self) -> &'static str {
        self.words()[0]
    }

    /// Which way the order runs, beside the name of its column: "newest first", "Z to A".
    pub fn says(self) -> &'static str {
        self.words()[1]
    }

    /// The same as a line of the column's own menu: "Newest first".
    pub fn title(self) -> &'static str {
        self.words()[2]
    }

    /// The same beside "Reverse": the order's name, "Oldest", or "Z to A" where the name says
    /// "reversed" again.
    pub fn way(self) -> &'static str {
        match self.label() {
            name if name.ends_with("reversed") => self.title(),
            name => name,
        }
    }

    fn words(self) -> [&'static str; 3] {
        let first = self == Order::by(self.column);
        let from_a = if self.descending { "Z to A" } else { "A to Z" };
        match (self.column, first) {
            (Column::Name, _) => [from_a; 3],
            (Column::Folder, true) => ["By folder", from_a, from_a],
            (Column::Folder, false) => ["By folder, reversed", from_a, from_a],
            (Column::Size, true) => ["Largest", "largest first", "Largest first"],
            (Column::Size, false) => ["Smallest", "smallest first", "Smallest first"],
            (Column::Modified, true) => ["Newest", "newest first", "Newest first"],
            (Column::Modified, false) => ["Oldest", "oldest first", "Oldest first"],
            (Column::Type, true) => ["By type", from_a, from_a],
            (Column::Type, false) => ["By type, reversed", from_a, from_a],
            (Column::Extension, true) => ["By extension", from_a, from_a],
            (Column::Extension, false) => ["By extension, reversed", from_a, from_a],
            (Column::Created, true) => ["Newest created", "newest first", "Newest first"],
            (Column::Created, false) => ["Oldest created", "oldest first", "Oldest first"],
            (Column::Opened, true) => ["Last opened", "last opened first", "Last opened first"],
            (Column::Opened, false) => [
                "Longest unopened",
                "longest unopened first",
                "Longest unopened first",
            ],
            (Column::Owner, true) => ["By owner", from_a, from_a],
            (Column::Owner, false) => ["By owner, reversed", from_a, from_a],
            (Column::Marks, true) => ["Marked first", "marked first", "Marked first"],
            (Column::Marks, false) => ["Marked first, reversed", "marked last", "Marked last"],
        }
    }

    pub fn sort(self) -> Sort {
        Sort {
            by: self.column.facts().sort,
            descending: self.descending,
        }
    }
}

/// A top hit: a row the history ranks first for the words typed, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct TopItem {
    pub item: Item,
    pub why: Why,
    pub of: Top,
}

/// What stands over the results as a top hit does. Each kind has a heading of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Top {
    /// An app from the system's menu (`Engine::apps`), which is no row of the results.
    App,
    /// A page of the system's settings (`Engine::pages_named`), which is none either.
    Page,
    Hit,
}

impl TopItem {
    /// The window's form of a top hit. One whose name holds the words only as letters in
    /// order (`Why::similar`) marks those letters, as the similar section's rows do.
    pub fn of(t: engine::TopHit, words: &[String]) -> TopItem {
        let item = if t.why.similar.is_some() {
            Item::similar(t.row, words)
        } else {
            Item::new(t.row, words)
        };
        TopItem {
            item,
            why: t.why,
            of: Top::Hit,
        }
    }

    /// The window's form of an app found for the words typed.
    pub fn app(a: engine::AppHit, words: &[String]) -> TopItem {
        TopItem::used(Item::app(&a, words), &a, Top::App)
    }

    /// The same of a page of the system's settings.
    pub fn page(a: engine::AppHit, words: &[String]) -> TopItem {
        TopItem::used(Item::page(&a, words), &a, Top::Page)
    }

    fn used(item: Item, a: &engine::AppHit, of: Top) -> TopItem {
        TopItem {
            item,
            why: Why {
                uses: a.uses,
                last_used: a.last_used,
                ..Why::default()
            },
            of,
        }
    }
}

/// The query read on the other keyboard layout, beside the one in the list.
#[derive(Debug, Clone)]
pub struct Other {
    pub reading: Reading,
    /// The layout tags: the typed one's, and the other's ("HE", "EN").
    pub typed_tag: String,
    pub tag: String,
    /// The other layout's name ("Hebrew"), for the block above the list.
    pub name: String,
    /// The reading in the line above the query, in the other layout's letters.
    pub text: String,
    /// The first rows of the reading not in the list, for the short block above it.
    pub items: Vec<Item>,
    /// How many the reading not in the list found, once known.
    pub count: Option<u64>,
    /// Whether `items` and `count` are this reading's. Until its rows come they are the
    /// previous keystroke's reading's, so the block and the line above the query stay up
    /// while typing on rather than vanishing for a frame; nothing is decided on them.
    pub came: bool,
    /// Which reading filled the list when this was made (`App::swapped`): after a swap the
    /// last rows belong to the other side, and are not kept.
    pub swapped: bool,
}

/// Rows of the other reading shown above the list.
pub const OTHER_ROWS: usize = 3;

/// Which reading of the query fills the list, when it is read on two keyboard layouts: the
/// typed one, or the other one (in the other layout's letters).
#[derive(Debug, Clone, Default)]
pub struct Readings {
    /// The query as read on the other layout, and what that found.
    pub other: Option<Other>,
    /// The other reading fills the list: the typed one found nothing, or Tab asked.
    pub swapped: bool,
    /// Tab chose which reading fills the list; the found counts no longer choose it, until
    /// the query changes.
    pub chosen: bool,
    /// How many the reading in the list found, once known.
    pub main_count: Option<u64>,
}

impl Readings {
    /// The typed reading found nothing, and the other reading fills the list in its place.
    /// The list swaps by itself only then, and keeps that reading while the query is typed
    /// on until the new counts choose. After Tab, the typed reading's own count says.
    pub fn typed_found_nothing(&self) -> bool {
        self.swapped
            && (!self.chosen
                || self
                    .other
                    .as_ref()
                    .is_some_and(|o| o.came && o.count == Some(0)))
    }

    /// The headings while the reading not in the list shows above it, for the typed `text`:
    /// the block's, then the list's, each as its words and the reading's text ("As Hebrew",
    /// "בה"; "As typed", "cv"). None while that reading has no rows to show.
    pub fn heads(&self, text: &str) -> Option<[(String, String); 2]> {
        let o = self.other.as_ref().filter(|o| !o.items.is_empty())?;
        let typed = (
            "As typed".to_string(),
            crate::data::typed_words(text).join(" "),
        );
        let other = (format!("As {}", o.name), o.text.clone());
        Some(if self.swapped {
            [typed, other]
        } else {
            [other, typed]
        })
    }

    /// The words to highlight in the rows of the list, for the typed `text`: the reading
    /// that fills it.
    pub fn list_words(&self, text: &str) -> Vec<String> {
        match &self.other {
            Some(o) if self.swapped => o.reading.words.clone(),
            _ => crate::data::words(text),
        }
    }

    /// The words that made the list, as typed, for the usage history: of the reading that
    /// fills it, which is what was meant when a second keyboard layout read the keys.
    pub fn list_typed(&self, text: &str) -> Vec<String> {
        match &self.other {
            Some(o) if self.swapped => o.reading.words.clone(),
            _ => crate::data::typed_words(text),
        }
    }

    /// When the found counts are in and Tab has not chosen: the list shows the typed reading
    /// unless it found nothing and the other found something. True when that swaps it, and
    /// the search must run again.
    pub fn settle(&mut self) -> bool {
        let (Some(main), Some(side)) = (
            self.main_count,
            self.other.as_ref().filter(|o| o.came).and_then(|o| o.count),
        ) else {
            return false;
        };
        if self.chosen {
            return false;
        }
        let (typed, other) = if self.swapped {
            (side, main)
        } else {
            (main, side)
        };
        let want = typed == 0 && other > 0;
        if want == self.swapped {
            return false;
        }
        self.swapped = want;
        true
    }
}

/// `rows`, rows `offset..` of `h`, made ready to show; with the line of each file's text that
/// holds a word, for a search inside files.
pub fn items_of(h: &Handle, offset: usize, rows: Vec<Row>, words: &[String]) -> Vec<Item> {
    let mut quotes = h.hit_lines(offset, rows.len()).into_iter();
    let inside = &h.query().content;
    let mut copies = h.copies_at(offset, rows.len()).into_iter();
    rows.into_iter()
        .map(|row| {
            let mut item = Item {
                copies: copies.next().unwrap_or(1),
                ..Item::new(row, words)
            };
            if let Some(quote) = quotes.next() {
                let due = quote.is_none();
                item.quoted(quote, inside);
                item.quote_due = due;
            }
            item
        })
        .collect()
}

/// The rows above the results in `order`: the apps the words name (`Engine::apps`), then, with
/// `pages`, the pages of the system's settings that they name, and in the newest order the index's
/// top hits that are not among them. In an order the person chose, rows of the same list out of
/// that order would look like a broken one; apps and pages are no rows of it.
/// `type:app` lists more apps, and with no words the apps used most. The first row is what Enter
/// opens: a file picked for these words before goes above a page that was never opened. Blocks: run
/// it off the interface thread.
pub fn top_rows(
    engine: &Engine,
    h: &Handle,
    words: &[String],
    order: Order,
    pages: bool,
) -> Vec<TopItem> {
    let limit = if h.query().file_type == Some(FileType::Apps) {
        APPS_LISTED
    } else {
        engine::APPS_SHOWN
    };
    let mut hits: Vec<TopItem> = engine
        .apps(h.query(), limit)
        .into_iter()
        .map(|a| TopItem::app(a, words))
        .collect();
    let pages = match pages {
        true => engine.pages_named(h.query()),
        false => Vec::new(),
    };
    let used = pages.iter().any(|p| p.uses > 0);
    let apps = hits.len();
    hits.extend(pages.into_iter().map(|p| TopItem::page(p, words)));
    if order != Order::NEWEST {
        return hits;
    }
    let shown: std::collections::HashSet<PathBuf> =
        hits.iter().map(|t| t.item.row.path.clone()).collect();
    // With copies merged, a file's copies are one top hit too: the best placed. Names fold
    // as the engine groups them, ASCII alone.
    let merge = h.merges();
    let mut copies = std::collections::HashSet::new();
    let mut fresh = engine
        .top_hits(h, if merge { 3 * TOP_HITS } else { TOP_HITS })
        .into_iter()
        .filter(|t| !shown.contains(&t.row.path))
        .filter(|t| {
            !merge || t.row.is_dir || copies.insert((t.row.name.to_ascii_lowercase(), t.row.size))
        });
    let fresh = fresh.by_ref().take(TOP_HITS);
    let fresh: Vec<TopItem> = fresh.map(|t| TopItem::of(t, words)).collect();
    let picked = |t: &TopItem| t.why.picked > 0 || t.why.pinned;
    // Before pages only what was picked: the others would push them down, and are rows of the list.
    if !used && hits.len() > apps && fresh.first().is_some_and(picked) {
        hits.splice(apps..apps, fresh.into_iter().take_while(picked));
    } else {
        hits.extend(fresh);
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every order has a name of its own, and its column's title says which way it runs.
    #[test]
    fn an_order_is_called_what_it_puts_first() {
        let words = |column, descending| {
            let order = Order { column, descending };
            (order.label(), order.says())
        };
        for (column, down, up) in [
            (Column::Name, ("Z to A", "Z to A"), ("A to Z", "A to Z")),
            (
                Column::Folder,
                ("By folder, reversed", "Z to A"),
                ("By folder", "A to Z"),
            ),
            (
                Column::Size,
                ("Largest", "largest first"),
                ("Smallest", "smallest first"),
            ),
            (
                Column::Modified,
                ("Newest", "newest first"),
                ("Oldest", "oldest first"),
            ),
            (
                Column::Opened,
                ("Last opened", "last opened first"),
                ("Longest unopened", "longest unopened first"),
            ),
            (
                Column::Marks,
                ("Marked first", "marked first"),
                ("Marked first, reversed", "marked last"),
            ),
        ] {
            assert_eq!(words(column, true), down);
            assert_eq!(words(column, false), up);
        }
        let mut names: Vec<&str> = Column::ALL
            .into_iter()
            .flat_map(|c| [Order::by(c), Order::by(c).clicked(c)])
            .map(Order::label)
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 2 * Column::ALL.len());
    }

    /// The three texts for one way of an order say the same, and beside "Reverse" none says so
    /// twice.
    #[test]
    fn a_column_s_two_orders_have_words_of_their_own() {
        for c in Column::ALL {
            let (first, other) = (Order::by(c), Order::by(c).reversed());
            for o in [first, other] {
                assert!(o.title().eq_ignore_ascii_case(o.says()), "{o:?}");
                assert!(o.title().starts_with(char::is_uppercase), "{o:?}");
                assert!(!o.way().contains("reversed"), "{o:?}");
            }
            assert_ne!(first.title(), other.title());
            assert_ne!(first.way(), other.way());
        }
        let ways = [Order::NEWEST, Order::by(Column::Type), Order::A_TO_Z];
        assert_eq!(
            ways.map(|o| o.reversed().way()),
            ["Oldest", "Z to A", "Z to A"]
        );
    }

    #[test]
    fn a_menu_offers_three_orders_and_those_by_the_columns_that_show() {
        let labels = |order: Order, shown: &[Column]| -> Vec<&str> {
            let all = order.offered(shown.iter().copied()).into_iter();
            all.map(Order::label).collect()
        };
        let most = ["Newest", "Largest", "A to Z"];
        assert_eq!(labels(Order::NEWEST, &[]), most);
        let shown = [Column::Name, Column::Type, Column::Size, Column::Created];
        let more = [&most[..], &["By type", "Newest created"]].concat();
        assert_eq!(labels(Order::LARGEST.reversed(), &shown), more);
        // By a column that does not show, whichever way.
        let owner = Order::by(Column::Owner).reversed();
        assert_eq!(
            labels(owner, &shown),
            [&more[..], &["By owner"]].concat(),
            "the one in use"
        );
    }

    #[test]
    fn a_click_on_a_title_orders_by_it_and_another_turns_the_order_round() {
        let size = Order::NEWEST.clicked(Column::Size);
        assert_eq!(size, Order::LARGEST);
        assert_eq!(size.clicked(Column::Size).label(), "Smallest");
        assert_eq!(size.clicked(Column::Size).clicked(Column::Size), size);
        assert_eq!(size.clicked(Column::Name), Order::A_TO_Z);
        let sort = Order::A_TO_Z.sort();
        assert_eq!((sort.by, sort.descending), (engine::SortBy::Name, false));
    }
    use engine::layout::Reading;

    fn other(count: Option<u64>) -> Other {
        Other {
            reading: Reading {
                query: engine::parse("בה", 0).unwrap(),
                layout: 1,
                words: vec!["בה".into()],
            },
            typed_tag: "EN".into(),
            tag: "HE".into(),
            name: "Hebrew".into(),
            text: "בה".into(),
            items: Vec::new(),
            count,
            came: true,
            swapped: false,
        }
    }

    #[test]
    fn the_other_reading_fills_the_list_only_when_the_typed_one_finds_nothing() {
        let mut r = Readings {
            other: Some(other(Some(4))),
            main_count: Some(0),
            ..Readings::default()
        };
        assert!(r.settle(), "typed found nothing, other found 4: swap");
        assert!(r.swapped && r.typed_found_nothing());
        assert_eq!(r.list_words("cv"), ["בה"]);
        // The counts now read from the list's side: the other (typed) found 0 again.
        r.main_count = Some(4);
        r.other = Some(other(Some(0)));
        assert!(!r.settle(), "already showing what found something");
        r.chosen = true;
        r.other = Some(other(Some(7)));
        assert!(!r.settle(), "Tab chose: the counts no longer do");
    }
}
