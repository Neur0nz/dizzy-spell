//! The menus: what can be done to the selected entry, the filters, and the order. Their lines
//! are the window's where it has the same (`appcore::menu`).

use super::state::Act;
use appcore::actions::{Remember, TRASH};
use appcore::columns::Column;
use appcore::filters::{self, Filter};
use appcore::home::FirstView;
use appcore::menu::{filter_choices, history_entries, Entry, Group};
use appcore::search::Order;
use engine::{Row, UsedItem};
use unicode_segmentation::UnicodeSegmentation;

/// What is open.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// What to do with this entry, of which the history holds `used`: `None` until it was asked.
    Actions {
        row: Box<Row>,
        used: Option<Option<UsedItem>>,
    },
    /// Whether to move this entry to the trash.
    Trash(Box<Row>),
    /// The filters, or the choices of one.
    Filter(Option<filters::Kind>),
    Order,
}

/// What choosing a line does.
#[derive(Debug, Clone, PartialEq)]
pub enum Run {
    Act(Act),
    Remember(Remember),
    Open(Kind),
    /// Take the filter of this kind away, or put this one in its place.
    Filter(filters::Kind, Option<Filter>),
    /// Search in a folder, whose name is typed next.
    InFolder,
    Saved(usize),
    Order(Order),
    Preview,
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pub kind: Kind,
    /// What is typed to narrow the lines.
    pub typed: String,
    /// The line that Enter takes.
    pub at: usize,
}

/// What the lines are made from.
pub struct About<'a> {
    pub text: &'a str,
    pub first: &'a FirstView,
    pub order: Order,
    pub picks: bool,
    /// Whether the preview shows; none where there is no room for it.
    pub preview: Option<bool>,
}

impl Menu {
    pub fn new(kind: Kind) -> Menu {
        // Enter keeps the file until the other line is chosen.
        let at = usize::from(matches!(kind, Kind::Trash(_)));
        Menu {
            kind,
            typed: String::new(),
            at,
        }
    }

    /// Type `s`, which narrows the lines. Not in the question before the trash: the line that
    /// Enter takes would be another one.
    pub fn write(&mut self, s: &str) {
        if !matches!(self.kind, Kind::Trash(_)) {
            self.typed.push_str(s);
            self.at = 0;
        }
    }

    pub fn erase(&mut self) {
        if let Some((i, _)) = self.typed.grapheme_indices(true).next_back() {
            self.typed.truncate(i);
            self.at = 0;
        }
    }

    /// The words in the field while nothing is typed.
    pub fn asks(&self) -> String {
        match &self.kind {
            Kind::Actions { row, .. } => format!("What to do with {}", row.name),
            Kind::Trash(row) => row.name.clone(),
            Kind::Filter(_) => "Filter by, or .pdf, dm:7d…".into(),
            Kind::Order => "Order by".into(),
        }
    }

    /// The lines, narrowed by what is typed.
    pub fn lines(&self, about: &About) -> Vec<Entry<Run>> {
        let typed = self.typed.trim();
        let q = typed.to_lowercase();
        let mut first = Vec::new();
        let all = match &self.kind {
            Kind::Actions { row, used } => {
                actions(row, used.as_ref().and_then(Option::as_ref), about)
            }
            Kind::Trash(_) => vec![
                Entry::new(
                    Group::Delete,
                    format!("Move to the {TRASH}"),
                    Run::Act(Act::Trash),
                ),
                Entry::new(Group::Delete, "Keep it", Run::Close).keys("Esc"),
            ],
            Kind::Filter(Some(kind)) if q.is_empty() => choices(*kind, about.text),
            Kind::Filter(_) if q.is_empty() => kinds(about),
            // What is typed is looked for in every choice, and may be a filter itself.
            Kind::Filter(_) => {
                if let Some(f) = Filter::typed(typed).filter(|f| f.kind != filters::Kind::Inside) {
                    let name = format!("{} {}", f.kind.label(), f.value());
                    first.push(Entry::new(Group::Add, name, Run::Filter(f.kind, Some(f))));
                }
                let each = filter_kinds().flat_map(|k| choices(k, about.text));
                each.chain(saved(about)).collect()
            }
            Kind::Order => orders(about.order),
        };
        first.extend(all.into_iter().filter(|e| e.matches(&q)));
        first
    }
}

fn actions(row: &Row, used: Option<&UsedItem>, about: &About) -> Vec<Entry<Run>> {
    let act = |group, name: &str, act| Entry::new(group, name, Run::Act(act));
    let open = if about.picks { "Use this path" } else { "Open" };
    let mut v = vec![act(Group::Open, open, Act::Open).keys("Enter")];
    let file = !engine::apps::is_launcher(&row.path);
    if file {
        v.push(act(Group::Open, "Edit in $EDITOR", Act::Edit).keys("Alt+E"));
        v.push(act(Group::Open, "Show in file manager", Act::Reveal).keys("Alt+R"));
        if !about.picks {
            let name = if row.is_dir {
                "Go there"
            } else {
                "Go to its folder"
            };
            v.push(act(Group::Open, name, Act::Go).keys("Alt+G"));
        }
    }
    v.push(act(Group::Copy, "Copy path", Act::Copy).keys("Alt+C"));
    v.push(act(Group::Copy, "Copy name", Act::CopyName));
    let view = |name: &str, run| Entry::new(Group::View, name, run);
    v.push(view("Order by…", Run::Open(Kind::Order)).keys("Alt+O"));
    v.push(view("Filter…", Run::Open(Kind::Filter(None))).keys("Ctrl+F"));
    if let Some(shows) = about.preview {
        let name = if shows {
            "Hide preview"
        } else {
            "Show preview"
        };
        v.push(view(name, Run::Preview).keys("Alt+P"));
    }
    // Without the words typed: what is pinned to them leads the window's results, not these.
    let history = history_entries(used, None).into_iter();
    v.extend(history.map(|e| e.map(Run::Remember)));
    if file {
        let ask = Run::Open(Kind::Trash(Box::new(row.clone())));
        v.push(Entry::new(
            Group::Delete,
            format!("Move to the {TRASH}…"),
            ask,
        ));
    }
    v
}

/// All but the words inside files, which are read in the window.
fn filter_kinds() -> impl Iterator<Item = filters::Kind> {
    let all = filters::Kind::ALL.into_iter();
    all.filter(|k| *k != filters::Kind::Inside)
}

/// The filters among the words of `text`.
fn in_use(text: &str) -> Vec<Filter> {
    let words = filters::words(text).into_iter();
    words.filter_map(Filter::parse).collect()
}

fn choices(kind: filters::Kind, text: &str) -> Vec<Entry<Run>> {
    let all = filter_choices(kind, &in_use(text), None).into_iter();
    all.map(|e| e.map(|f| Run::Filter(kind, f))).collect()
}

fn kinds(about: &About) -> Vec<Entry<Run>> {
    let used = in_use(about.text);
    let mut v: Vec<Entry<Run>> = filter_kinds()
        .map(|k| {
            let now = used.iter().find(|f| f.kind == k).map(Filter::value);
            Entry::new(Group::FilterBy, k.name(), Run::Open(Kind::Filter(Some(k))))
                .keys(k.syntax())
                .on(now.is_some())
                .note(now.unwrap_or_default())
        })
        .collect();
    v.push(Entry::new(Group::FilterBy, "In folder", Run::InFolder).keys("in:"));
    v.extend(saved(about));
    v
}

fn saved(about: &About) -> Vec<Entry<Run>> {
    let all = about.first.saved.iter().enumerate();
    let entry = |(i, s): (usize, &appcore::store::Saved)| {
        Entry::new(Group::Saved, format!("@{}", s.name), Run::Saved(i)).note(s.described())
    };
    all.map(entry).collect()
}

fn orders(now: Order) -> Vec<Entry<Run>> {
    let columns = [Column::Folder, Column::Type, Column::Extension];
    let entry =
        |o: Order| Entry::new(Group::Order, o.label(), Run::Order(o)).on(o.column == now.column);
    let mut v: Vec<_> = now.offered(columns).into_iter().map(entry).collect();
    let other = now.reversed();
    v.push(Entry::new(Group::More, "Reverse", Run::Order(other)).note(other.way()));
    v
}

/// `text` with the filter of `kind` taken away, and `f` in its place if there is one.
pub fn with_filter(text: &str, kind: filters::Kind, f: Option<Filter>) -> String {
    let of_kind = |w: &&str| Filter::parse(w).is_some_and(|f| f.kind == kind);
    let kept = filters::words(text).into_iter().filter(|w| !of_kind(w));
    let mut words: Vec<&str> = kept.collect();
    // First, where the words end in a quote not closed yet: it would take the filter in.
    let open = text.matches('"').count() % 2 == 1;
    if let Some(f) = &f {
        words.insert(if open { 0 } else { words.len() }, &f.word);
    }
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_replaces_the_one_of_its_kind() {
        let pdf = Filter::parse("ext:pdf");
        let ext = filters::Kind::Ext;
        assert_eq!(
            with_filter("a ext:rs dm:7d", ext, pdf.clone()),
            "a dm:7d ext:pdf"
        );
        assert_eq!(with_filter("a ext:rs", ext, None), "a");
        assert_eq!(with_filter("\"a b", ext, pdf), "ext:pdf \"a b");
    }

    #[test]
    fn what_is_typed_is_looked_for_in_every_filter() {
        let first = FirstView::default();
        let about = About {
            text: "size:>1gb",
            first: &first,
            order: Order::NEWEST,
            picks: false,
            preview: None,
        };
        let names = |typed: &str| -> Vec<String> {
            let mut m = Menu::new(Kind::Filter(None));
            m.typed = typed.into();
            m.lines(&about).into_iter().map(|e| e.name).collect()
        };
        assert_eq!(names("7 days"), ["Last 7 days"]);
        assert_eq!(names(".rs"), ["ext .rs"]);
        let size = &Menu::new(Kind::Filter(None)).lines(&about)[2];
        assert_eq!((size.on, size.note.as_str()), (true, "over 1 GB"));
    }
}
