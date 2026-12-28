//! A made-up home folder of any size, the same for a seed on every machine: a few files written
//! by hand, whose text can be searched, among as many generated ones as asked for.

use index_core::{ChangeError, FirstIndex, FolderId, ROOT};

const KB: u64 = 1000;
const MB: u64 = 1000 * KB;
const GB: u64 = 1000 * MB;
const DAY: i64 = 86_400;

/// Path below the home folder, size, hours since it changed, the text inside.
pub const BY_HAND: &[(&str, u64, i64, &str)] = &[
    (
        "Documents/Reports/Report 2026 Q4 draft.docx",
        180 * KB,
        3,
        "The station ran 91 days out of 92, inside its budget.",
    ),
    ("Downloads/weather-report-export.csv", 560 * KB, 27, ""),
    ("Projects/weather-station/src/report.rs", 9 * KB, 120, ""),
    ("Documents/Reports/Energy report.pdf", 840 * KB, 330, ""),
    (
        "Documents/Reports/Annual report 2025.pdf",
        1900 * KB,
        7250,
        "Income, costs and the budget for the year.",
    ),
    ("Documents/Invoices/Invoice 1042.pdf", 96 * KB, 30, ""),
    (
        "Documents/Invoices/invoice-template.xlsx",
        38 * KB,
        2900,
        "",
    ),
    (
        "Projects/weather-station/README.md",
        3 * KB,
        76,
        "Eight sensors and a mast. The budget is in Documents.",
    ),
    (
        "Projects/weather-station/data/readings.db",
        1200 * MB,
        1,
        "",
    ),
    (
        "Documents/Mast/Second mast.docx",
        61 * KB,
        9,
        "The council agreed to a budget for the second mast.",
    ),
    (
        "Documents/Notes/Fence.md",
        KB,
        144,
        "Three quotes. The cheapest is inside the budget.",
    ),
    ("Documents/Résumé.pdf", 120 * KB, 4100, ""),
    (
        "Documents/Budget 2027.xlsx",
        77 * KB,
        26,
        "Budget by month.",
    ),
    ("Videos/Garden timelapse.mp4", 2400 * MB, 1900, ""),
    ("Videos/Alps 2025.mp4", 5800 * MB, 4900, ""),
    ("Downloads/fedora-workstation.iso", 2900 * MB, 410, ""),
    ("Backups/station-backup.tar.gz", 1100 * MB, 170, ""),
];

const PLACES: &[&str] = &[
    "Alps", "Harbour", "Garden", "Lisbon", "Birthday", "Kyoto", "Lake", "Wedding", "Snow", "Coast",
    "Forest", "Market",
];
const NOUNS: &[&str] = &[
    "river", "lantern", "copper", "meadow", "signal", "harbor", "winter", "paper", "orbit",
    "maple", "ember", "cloud", "stone", "violet", "engine", "mirror", "falcon", "ticket", "garden",
    "anchor",
];
const WORDS: &[&str] = &[
    "report",
    "budget",
    "invoice",
    "meeting notes",
    "contract",
    "summary",
    "plan",
    "letter",
    "receipt",
    "insurance",
    "schedule",
    "proposal",
    "minutes",
    "estimate",
    "tax return",
    "manual",
];
const CODE: &[&str] = &[
    "index", "utils", "parser", "server", "client", "config", "types", "render", "store", "router",
    "cache", "events", "schema", "query", "worker", "format", "logger", "errors", "helpers",
    "main",
];
const DOC_EXT: &[&str] = &["pdf", "docx", "xlsx", "pptx", "odt", "txt", "md"];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len() as u64) as usize]
    }
}

/// What the index is made from, by name of the folders above.
pub struct Home {
    pub index: FirstIndex,
    folders: std::collections::HashMap<String, FolderId>,
    now: i64,
}

impl Home {
    /// `home`, as `/home/you`, with the files written by hand.
    pub fn new(home: &str, now: i64) -> Home {
        let mut h = Home {
            index: FirstIndex::new(),
            folders: Default::default(),
            now,
        };
        h.folders.insert(String::new(), ROOT);
        for &(path, size, hours, _) in BY_HAND {
            h.file(&format!("{home}/{path}"), size, now - hours * 3600);
        }
        h
    }

    /// The folder at `path`, made with those above it when it is new.
    fn folder(&mut self, path: &str) -> FolderId {
        let path = path.trim_start_matches('/');
        if let Some(&id) = self.folders.get(path) {
            return id;
        }
        let (above, name) = path.rsplit_once('/').unwrap_or(("", path));
        let parent = self.folder(above);
        let id = self
            .index
            .add_folder(parent, name.as_bytes(), self.now - DAY);
        let id = id.expect("a folder's name is not empty");
        self.folders.insert(path.to_string(), id);
        id
    }

    pub fn file(&mut self, path: &str, size: u64, modified: i64) {
        let (above, name) = path.rsplit_once('/').expect("a file is in a folder");
        let parent = self.folder(above);
        self.put(parent, name, size, modified)
            .expect("a file's name is not empty");
    }

    fn put(
        &mut self,
        parent: FolderId,
        name: &str,
        size: u64,
        modified: i64,
    ) -> Result<(), ChangeError> {
        self.index.add_file(parent, name.as_bytes(), size, modified)
    }

    fn new_folder(&mut self, parent: FolderId, name: &str, modified: i64) -> FolderId {
        let id = self.index.add_folder(parent, name.as_bytes(), modified);
        id.expect("a folder's name is not empty")
    }

    /// Generated folders until there are `n` entries. Each folder made has a number of its own in
    /// its name, and each file one in its folder, so that no two share a name.
    pub fn fill(&mut self, home: &str, n: usize, seed: u64) {
        let mut r = Rng(seed | 1);
        let [pictures, music, documents, projects, backups] =
            ["Pictures", "Music", "Documents", "Projects", "Backups"]
                .map(|f| self.folder(&format!("{home}/{f}")));
        let mut made = 0u64;
        while self.index.len() < n {
            made += 1;
            let age = r.below(3000) as i64;
            let when = self.now - age * DAY - r.below(86_400) as i64;
            let year = 2026 - age / 365;
            match r.below(10) {
                0..=1 => {
                    let f =
                        self.new_folder(pictures, &format!("{year} {} {made}", r.of(PLACES)), when);
                    let from = r.below(8000);
                    for i in 0..60 + r.below(200) {
                        let raw = r.below(6) == 0;
                        let ext = if raw { "dng" } else { "jpg" };
                        let size = if raw { 22 * MB } else { 2 * MB } + r.below(6 * MB);
                        let _ = self.put(
                            f,
                            &format!("IMG_{:04}.{ext}", from + i),
                            size,
                            when + i as i64 * 40,
                        );
                    }
                }
                2 => {
                    let f = self.new_folder(
                        music,
                        &format!("{} {} {made}", r.of(NOUNS), r.of(NOUNS)),
                        when,
                    );
                    for i in 1..8 + r.below(8) {
                        let name = format!("{i:02} {} {}.flac", r.of(NOUNS), r.of(NOUNS));
                        let _ = self.put(f, &name, 18 * MB + r.below(20 * MB), when);
                    }
                }
                3 => {
                    let f =
                        self.new_folder(documents, &format!("{} {year} {made}", r.of(NOUNS)), when);
                    for i in 0..10 + r.below(40) {
                        let name = format!("{} {} {i}.{}", r.of(NOUNS), r.of(WORDS), r.of(DOC_EXT));
                        let _ =
                            self.put(f, &name, 8 * KB + r.below(3 * MB), when + i as i64 * 3600);
                    }
                }
                4 => {
                    let size = 200 * MB + r.below(4 * GB);
                    let _ = self.put(
                        backups,
                        &format!("{year}-{} {made}.tar.gz", r.of(NOUNS)),
                        size,
                        when,
                    );
                }
                _ => {
                    let p = self.new_folder(
                        projects,
                        &format!("{}-{}-{made}", r.of(NOUNS), r.of(CODE)),
                        when,
                    );
                    let _ = self.put(p, "README.md", 3 * KB, when);
                    let _ = self.put(p, "package.json", KB, when);
                    let modules = self.new_folder(p, "node_modules", when);
                    let src = self.new_folder(p, "src", when);
                    for (top, ext) in std::iter::once((src, "ts")).chain(
                        (0..12 + r.below(30))
                            .map(|i| {
                                (
                                    self.new_folder(
                                        modules,
                                        &format!("{}-{}{i}", r.of(CODE), r.of(NOUNS)),
                                        when,
                                    ),
                                    "js",
                                )
                            })
                            .collect::<Vec<_>>(),
                    ) {
                        for i in 0..6 + r.below(24) {
                            let name = format!("{}-{}{i}.{ext}", r.of(CODE), r.of(CODE));
                            let _ = self.put(top, &name, 200 + r.below(60 * KB), when);
                        }
                    }
                }
            }
        }
    }

    /// From a list made beforehand: a line for each entry in tree order, `depth`, how many bytes
    /// its name shares with the line before, the rest of the name, and its size (none for a
    /// folder) and age in hours, between tabs.
    pub fn from_list(list: &str, now: i64) -> Option<Home> {
        let mut h = Home {
            index: FirstIndex::new(),
            folders: Default::default(),
            now,
        };
        let mut above = vec![ROOT];
        let mut name = String::new();
        for line in list.lines() {
            let mut f = line.split('\t');
            let depth: usize = f.next()?.parse().ok()?;
            let shared: usize = f.next()?.parse().ok()?;
            name.truncate(shared);
            name.push_str(f.next()?);
            let size = f.next()?;
            let modified = now - f.next()?.parse::<i64>().ok()? * 3600;
            above.truncate(depth + 1);
            match size {
                "" => {
                    let id = h.new_folder(*above.last()?, &name, modified);
                    above.push(id);
                }
                s => h
                    .put(*above.last()?, &name, s.parse().ok()?, modified)
                    .ok()?,
            }
        }
        Some(h)
    }
}
