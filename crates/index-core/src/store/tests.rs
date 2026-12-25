//! The store against a disk that crashes, fills up and is damaged. The property in every test:
//! opening what is on disk gives exactly the state of some published version, never a mixture,
//! never a panic; and with nothing lost it gives the last version.

use super::disk::model::Model;
use super::*;
use crate::attr::{AttrSet, Attrs};
use crate::base::tests::sample;
use crate::base::{BuildOptions, ROOT};
use crate::needle::MAX_NEEDLE;
use crate::tree::FolderId;
use std::collections::BTreeMap;

/// Every living entry: path, folder ID, and values, the optional attributes' included; and the
/// mark. Two snapshots with the same dump are the same state as far as anything outside the
/// index can tell, folder IDs included.
type Dump = (
    Vec<(Vec<Vec<u8>>, Option<FolderId>, bool, u64, i64, Extra)>,
    Option<Vec<u8>>,
);

/// An entry's optional attributes: created, accessed, owner, flags.
type Extra = (i64, i64, u32, u8);

fn extra(a: Attrs) -> Extra {
    (a.created, a.accessed, a.owner, a.flags)
}

fn dump(s: &Snapshot) -> Dump {
    let mut out = Vec::new();
    let mut stack = vec![(ROOT, Vec::<Vec<u8>>::new())];
    while let Some((f, path)) = stack.pop() {
        for hit in s.children(f).expect("a living folder") {
            let e = s.entry(hit).expect("a living entry");
            let mut p = path.clone();
            p.push(e.name.to_vec());
            if let Some(g) = e.folder {
                stack.push((g, p.clone()));
            }
            out.push((p, e.folder, e.is_dir, e.size, e.modified, extra(e.extra)));
        }
    }
    out.sort();
    (out, s.mark().map(<[u8]>::to_vec))
}

fn tiny() -> BuildOptions {
    BuildOptions {
        segment_rows: 3,
        block_rows: 2,
        bitmap_rows: 4,
        dir_chunk: 2,
        leaf_pieces: 2,
        name_chunk_bytes: MAX_NEEDLE + 1,
        count_chunk: 2,
        plain_name_sort: false,
        attrs: crate::attr::AttrSet::EMPTY,
        packed: false,
    }
}

fn base() -> Arc<Base> {
    Arc::new(Base::build(&sample(), &tiny()).unwrap())
}

/// Every optional attribute.
const ALL: AttrSet = AttrSet::CREATED
    .union(AttrSet::ACCESSED)
    .union(AttrSet::OWNER)
    .union(AttrSet::FLAGS)
    .union(AttrSet::ONLINE);

/// The two kinds of index each crash and damage test runs on: one keeping no optional
/// attribute, saved as before they existed, and one keeping them all.
const KINDS: [AttrSet; 2] = [AttrSet::EMPTY, ALL];

/// `base`, keeping `attrs`, with values of every kind when it keeps any.
fn base_with(attrs: AttrSet) -> Arc<Base> {
    if attrs.is_empty() {
        return base();
    }
    let mut r = Rng(0x0A77_5EED);
    let extra: Vec<Attrs> = sample().iter().map(|_| values(&mut r)).collect();
    let opt = BuildOptions { attrs, ..tiny() };
    Arc::new(Base::build_attrs(&sample(), &extra, &opt).unwrap())
}

/// Random values of the optional attributes: unknown, extreme and ordinary, and flag bits of
/// every kind, those no index keeps included.
fn values(r: &mut Rng) -> Attrs {
    const TIMES: [i64; 6] = [Attrs::UNKNOWN_TIME, i64::MIN + 1, -1, 0, 5, i64::MAX];
    Attrs {
        created: TIMES[r.below(TIMES.len())],
        accessed: TIMES[r.below(TIMES.len())],
        owner: [0, 1, 1000, u32::MAX - 1, Attrs::UNKNOWN_OWNER][r.below(5)],
        flags: r.below(256) as u8,
    }
}

fn opts(checkpoint_bytes: u64) -> StoreOptions {
    StoreOptions {
        checkpoint_bytes,
        sync_interval: Duration::ZERO,
        retry_interval: Duration::ZERO,
        ..Default::default()
    }
}

/// `opts` with the row side opened on disk, read through the pager.
fn paged(checkpoint_bytes: u64) -> StoreOptions {
    StoreOptions {
        rows: RowPlace::Disk,
        ..opts(checkpoint_bytes)
    }
}

/// `opts` as for a folder on a hard drive.
fn hard_drive(checkpoint_bytes: u64) -> StoreOptions {
    StoreOptions {
        rows: RowPlace::Ram,
        hard_drive: true,
        ..opts(checkpoint_bytes)
    }
}

/// `opts` with the names held as compressed pages (and the row side on disk).
fn compressed(checkpoint_bytes: u64) -> StoreOptions {
    StoreOptions {
        names: NamePlace::Compressed,
        ..paged(checkpoint_bytes)
    }
}

/// Open a copy of `model` with its names compressed, twice: the first opening compresses them
/// when the names file has no pages and saves them, the second reads the pages. Both must
/// read as `want`, and pass the audit.
fn check_compressed(model: &Model, want: &Dump) {
    let copy = model.clean_copy();
    for round in 0..2 {
        let (_store, s) = match Store::open_on(Box::new(copy.clone()), b"src", compressed(1 << 20))
        {
            Ok(x) => x,
            Err(e) => panic!("the store did not open with compressed names (round {round}): {e}"),
        };
        assert!(s.base.names.dictionary().is_compressed());
        assert_eq!(
            &dump(&s),
            want,
            "compressed names read as raw (round {round})"
        );
        audit(&s, &mut || true).expect("the audit passes");
        let names = copy.clone().read(&file_named(&copy, "names-")).unwrap();
        let p = super::file::Parsed::parse(&names, super::file::Kind::Names).unwrap();
        assert!(p.has(17), "the names file holds the pages after an opening");
    }
}

/// How many times the stated number of seeds to run: `PROPTEST_SCALE`, as for the property
/// tests, so the deep tier searches these laws twenty times harder.
fn scaled(n: u64) -> u64 {
    let scale = std::env::var("PROPTEST_SCALE")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    ((n as f64 * scale).round() as u64).max(1)
}

/// A small deterministic generator.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

const NAMES: [&[u8]; 9] = [
    b"a.txt",
    b"B.txt",
    b"docs",
    b"src",
    b"new",
    b"N\xc3\xa9w.rs",
    b"zz",
    b"main.rs",
    b"x.y.z",
];

/// One random change, applied through the writer's public calls. An index that keeps optional
/// attributes is given values for them, drawn after the rest, so that an index keeping none
/// sees the changes it always has.
fn change(w: &mut Writer, r: &mut Rng, folders: &mut Vec<FolderId>) {
    let with = !w.last().attrs().is_empty();
    let parent = folders[r.below(folders.len())];
    let name = NAMES[r.below(NAMES.len())];
    match r.below(11) {
        10 => {
            w.set_mark(name);
        }
        0..=3 => {
            let (size, modified) = (r.below(4) as u64, r.below(3) as i64 - 1);
            let extra = if with { values(r) } else { Attrs::default() };
            let _ = w.put_file_with(parent, name, size, modified, &extra);
        }
        4..=5 => {
            let modified = r.below(3) as i64;
            let extra = if with { values(r) } else { Attrs::default() };
            if let Ok(f) = w.put_folder_with(parent, name, modified, &extra) {
                folders.push(f);
            }
        }
        6..=7 => {
            w.remove(parent, name);
        }
        _ => {
            let to = folders[r.below(folders.len())];
            let to_name = NAMES[r.below(NAMES.len())];
            let _ = w.rename(parent, name, to, to_name);
        }
    }
}

/// A run of batches against a store on `model`. Returns the dumps of every version published.
struct Run {
    w: Writer,
    store: Store,
    folders: Vec<FolderId>,
    dumps: BTreeMap<u64, Dump>,
    /// Parts of merges saved with more to come.
    parts: u64,
}

impl Run {
    fn create(model: &Model, opt: StoreOptions) -> Run {
        Run::create_with(model, opt, AttrSet::EMPTY)
    }

    /// `create`, for an index keeping `attrs`.
    fn create_with(model: &Model, opt: StoreOptions, attrs: AttrSet) -> Run {
        let (store, s) =
            Store::create_on(Box::new(model.clone()), b"src", base_with(attrs), opt).unwrap();
        Run::start(store, &s)
    }

    fn start(store: Store, s: &Arc<Snapshot>) -> Run {
        // A merge in parts of about one segment, so that it takes several.
        let parts = WriterOptions {
            merge_segments: 1,
            ..WriterOptions::default()
        };
        let mut w = Writer::new(s, parts);
        w.keep_journal(true);
        let mut dumps = BTreeMap::new();
        dumps.insert(s.version, dump(s));
        Run {
            w,
            store,
            folders: (0..s.tree.dir.ids())
                .filter(|&f| s.tree.dir.get(f).is_some())
                .collect(),
            dumps,
            parts: 0,
        }
    }

    /// `batches` batches of up to `size` changes each; now and then a writer that fails part way
    /// through and starts again.
    fn batches(&mut self, r: &mut Rng, batches: usize, size: usize) {
        for _ in 0..batches {
            for _ in 0..1 + r.below(size) {
                change(&mut self.w, r, &mut self.folders);
            }
            if r.below(12) == 0 {
                self.w = self.w.restart();
                continue;
            }
            if let Some(s) = self.w.publish() {
                let changes = self.w.take_journal();
                self.store.save(&s, &changes);
                self.dumps.insert(s.version, dump(&s));
            }
            // Now and then a dictionary rewrite or a part of a merge, which may go on after
            // the batches to come, as the writer thread does them: right after a publish.
            let merged = match (r.below(8), self.w.merging()) {
                (0, _) | (4.., true) => self.w.merge_part(),
                (1, _) => self.w.rewrite_dictionary().ok(),
                _ => None,
            };
            if let Some(mut s) = merged {
                if self.w.merging() {
                    self.store.save_part(&s);
                    self.parts += 1;
                } else {
                    self.store.save(&s, &[]);
                }
                // Rows that belong on disk go there, after a part too.
                if let Some(base) = self.store.rehome(&s) {
                    s = self.w.swap_base(base).expect("nothing changed since");
                }
                self.dumps.insert(s.version, dump(&s));
            }
        }
    }

    fn last(&self) -> u64 {
        *self.dumps.keys().last().unwrap()
    }
}

/// Open `model`, and check it holds exactly one of `dumps`, at `floor` or later. Returns the
/// version found.
fn check_open(model: &Model, dumps: &BTreeMap<u64, Dump>, floor: u64) -> u64 {
    // Read with the row side on disk first, from a copy (opening writes a checkpoint): it
    // must hold the same version as reading it all into RAM.
    let (_paged_store, ps) =
        match Store::open_on(Box::new(model.clean_copy()), b"src", paged(1 << 20)) {
            Ok(x) => x,
            Err(e) => panic!("the store did not open with its rows on disk: {e}"),
        };
    let (_store, s) = match Store::open_on(Box::new(model.clone()), b"src", opts(1 << 20)) {
        Ok(x) => x,
        Err(e) => panic!("the store did not open: {e}"),
    };
    assert_eq!(ps.version, s.version);
    assert_eq!(dump(&ps), dump(&s), "the rows on disk read as in RAM");
    // As from a hard drive: read front to back, the lists built again from the name IDs.
    let (_hard_store, hs) =
        match Store::open_on(Box::new(model.clean_copy()), b"src", hard_drive(1 << 20)) {
            Ok(x) => x,
            Err(e) => panic!("the store did not open as from a hard drive: {e}"),
        };
    assert_eq!(
        dump(&hs),
        dump(&s),
        "a hard drive's opening reads as the usual one"
    );
    assert_eq!(hs.base.segments.len(), s.base.segments.len());
    for (a, b) in hs.base.segments.iter().zip(&s.base.segments) {
        assert!(
            a.postings == b.postings,
            "the lists built again are the saved ones"
        );
    }
    check_compressed(model, &dump(&s));
    assert!(ps.base.segments.iter().all(|g| g.name_ids.on_disk()));
    let plain = crate::base::tests::plain_parts;
    assert_eq!(
        plain(&ps.base.plain_bytes()),
        plain(&s.base.plain_bytes()),
        "the row side on disk counts as in RAM"
    );
    let p = _paged_store.pager().stats();
    assert!(!p.damaged && p.misses > 0, "{p:?}");
    let v = s.version;
    let want = dumps
        .get(&v)
        .unwrap_or_else(|| panic!("version {v} was never published"));
    assert_eq!(
        &dump(&s),
        want,
        "version {v} differs from what was published"
    );
    assert!(
        v >= floor,
        "version {v} is older than the checkpoint {floor}"
    );
    v
}

#[test]
fn a_created_store_opens_as_created() {
    let model = Model::default();
    let run = Run::create(&model, opts(1 << 20));
    assert_eq!(check_open(&model, &run.dumps, 0), 0);
    assert!(matches!(
        Store::open_on(Box::new(model.clone()), b"other", opts(1)),
        Err(OpenError::Incompatible(_))
    ));
    assert!(matches!(
        Store::open_on(Box::new(Model::default()), b"src", opts(1)),
        Err(OpenError::Missing)
    ));
}

/// A save that opens but cannot be written anew (a full drive) is an index all the same: it
/// answers, says that saving failed, and the files still open once there is room.
#[test]
fn a_save_opens_from_a_full_drive() {
    let model = Model::default();
    drop(Run::create(&model, opts(1 << 20)));
    let want = dump(
        &Store::open_on(Box::new(model.clean_copy()), b"src", opts(1 << 20))
            .unwrap()
            .1,
    );
    // Full from the first write, and after each one the open makes before it is done.
    for left in 0..12 {
        let full = model.clean_copy();
        full.0.lock().unwrap().budget = Some(left);
        let (store, s) = Store::open_on(Box::new(full.clone()), b"src", opts(1 << 20))
            .unwrap_or_else(|e| panic!("full after {left}: {e}"));
        assert_eq!(dump(&s), want, "full after {left}");
        drop(store);
        full.0.lock().unwrap().budget = None;
        let again = Store::open_on(Box::new(full), b"src", opts(1 << 20));
        assert_eq!(dump(&again.unwrap().1), want, "full after {left}");
    }
}

/// A new save that a full drive cuts short, at any write, leaves none of its files behind,
/// whether or not it replaced an older one. A drive that fails altogether may leave files, but
/// never a manifest without those it names.
#[test]
fn a_save_that_fails_leaves_no_files() {
    let old = Model::default();
    drop(Run::create(&old, opts(1 << 20)));
    for model in [Model::default(), old] {
        for only_room in [true, false] {
            let mut failed = 0;
            for left in 0.. {
                let m = model.clean_copy();
                {
                    let mut s = m.0.lock().unwrap();
                    (s.budget, s.only_room) = (Some(left), only_room);
                }
                let disk = Box::new(m.clone());
                let done = Store::create_on(disk, b"src", base(), opts(1 << 20)).is_ok();
                let names = m.names();
                if done {
                    break;
                }
                failed += 1;
                if names.iter().any(|n| n == MANIFEST) {
                    assert!(!only_room, "full after {left}: {names:?}");
                    let again = Store::open_on(Box::new(m.clean_copy()), b"src", opts(1 << 20));
                    again.unwrap_or_else(|e| panic!("failed after {left}: {e}"));
                } else if only_room {
                    assert_eq!(names, Vec::<String>::new(), "full after {left}");
                }
            }
            assert!(failed > 5, "{failed}");
        }
    }
}

/// `FirstIndex::save`, the save written as it is built, leaves nothing but the lock either
/// when it fails after some of its files are done.
#[test]
fn a_first_save_that_fails_leaves_no_files() {
    let dir = testkit::TempDir::new();
    let saved = Store::create_first(&dir, b"src", opts(1 << 20), |files| {
        files.names(parts::names_plan(&base().names))?;
        assert!(dir.join(names_file(0)).exists());
        Err::<FirstParts, OpenError>(io::Error::other("the drive is full").into())
    });
    assert!(matches!(saved, Err(OpenError::Io(_))));
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].file_name(), LOCK);
}

#[test]
fn the_opener_chooses_the_packed_profile_and_the_answers_stay() {
    let model = Model::default();
    let run = Run::create(&model, opts(1 << 20));
    drop(run);
    let open = |packed: bool| {
        let o = StoreOptions {
            packed,
            ..opts(1 << 20)
        };
        let (store, s) = Store::open_on(Box::new(model.clone()), b"src", o).unwrap();
        drop(store);
        s
    };
    let (plain, packed) = (open(false), open(true));
    assert!(packed.base.opt.packed && !plain.base.opt.packed);
    assert!(packed.base.segments.iter().all(|seg| seg.is_packed()));
    assert_eq!(dump(&plain), dump(&packed));
    crate::validate::validate_snapshot(&packed).unwrap();
    // Saved again from the packed profile, the files are the same.
    let again = Model::default();
    drop(Store::create_on(
        Box::new(again.clone()),
        b"src",
        packed.base.clone(),
        opts(1 << 20),
    ));
    let reread = Store::open_on(Box::new(again), b"src", opts(1 << 20))
        .unwrap()
        .1;
    assert_eq!(dump(&reread), dump(&plain));
}

#[test]
fn opening_leaves_the_three_byte_table_to_warm() {
    let model = Model::default();
    let _run = Run::create(&model, opts(1 << 20));
    let (_store, s) = Store::open_on(Box::new(model), b"src", opts(1 << 20)).unwrap();
    let counts = &s.base.names.counts;
    let d = s.base.names.dictionary();
    assert!(!counts.g3_built());
    let fresh = crate::counts::CountTables::build(d);
    fresh.g3(d);
    assert_eq!(counts.lookup(b"fi"), fresh.lookup(b"fi"));
    assert_eq!(
        counts.lookup(b"ile"),
        None,
        "counted by scanning until warm"
    );
    assert!(!counts.g3_built(), "a query never builds it");
    s.warm();
    for q in [&b"a"[..], b"fi", b"ile", b"txt", b"zzz"] {
        assert_eq!(counts.lookup(q), fresh.lookup(q), "query {q:?}");
    }
}

#[test]
fn nothing_lost_opens_the_last_version_with_its_folder_ids() {
    let seeds = scaled(14);
    let merges: u64 = KINDS.iter().map(|&attrs| nothing_lost(attrs, seeds)).sum();
    // More than 5 in 14 seeds for each kind; when PROPTEST_SCALE runs fewer seeds, the same
    // share over the kinds together, since a seed or two of one kind may happen to merge
    // nothing.
    assert!(
        merges * 14 > 5 * seeds * KINDS.len() as u64,
        "merges and rewrites ran: {merges} in {seeds} seeds of each kind"
    );
}

/// The options of the store of a seed: every other one reads its rows from disk, so that what
/// a part of a merge writes goes there before the checkpoint that names it.
fn seeded(seed: u64, checkpoint_bytes: u64) -> StoreOptions {
    if seed.is_multiple_of(2) {
        paged(checkpoint_bytes)
    } else {
        opts(checkpoint_bytes)
    }
}

/// The merges and rewrites the runs did.
fn nothing_lost(attrs: AttrSet, seeds: u64) -> u64 {
    let (mut merges, mut parts) = (0, 0);
    for seed in 1..1 + seeds {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let model = Model::default();
        // Small logs, so that checkpoints come often.
        let opt = seeded(seed, 200 + r.below(2000) as u64);
        let mut run = Run::create_with(&model, opt, attrs);
        run.batches(&mut r, 30, 6);
        merges += run.w.merges();
        parts += run.parts;
        let last = run.last();
        let v = check_open(&model.clean_copy(), &run.dumps, last);
        assert_eq!(v, last, "seed {seed}");
        // The reopened store carries on, and opens again at its own last version.
        let (store, s) = Store::open_on(Box::new(model.clone()), b"src", opts(300)).expect("opens");
        assert_eq!(
            s.attrs(),
            attrs,
            "the store gives the base its saved attributes"
        );
        let mut run2 = Run::start(store, &s);
        run2.dumps.extend(
            run.dumps
                .clone()
                .into_iter()
                .filter(|(k, _)| *k < s.version),
        );
        run2.batches(&mut r, 20, 6);
        let last2 = run2.last();
        assert_eq!(check_open(&model.clean_copy(), &run2.dumps, last2), last2);
    }
    if seeds >= 14 {
        assert!(
            merges * 14 > 5 * seeds,
            "{attrs:?}: merges and rewrites ran: {merges} in {seeds} seeds"
        );
        assert!(
            parts >= seeds / 2,
            "{attrs:?}: {parts} parts of merges had more to come"
        );
    }
    merges
}

/// A store whose names are compressed from its creation keeps them compressed through
/// batches, merges and dictionary rewrites, saves their pages, and opens as published, with
/// raw names or compressed ones.
#[test]
fn compressed_names_stay_compressed_through_merges_and_open_as_published() {
    let mut merges = 0;
    let seeds = scaled(4);
    for seed in 1..1 + seeds {
        let mut r = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
        let model = Model::default();
        let opt = StoreOptions {
            names: NamePlace::Compressed,
            ..opts(200 + r.below(2000) as u64)
        };
        let mut run = Run::create(&model, opt);
        assert!(run.w.last().base.names.dictionary().is_compressed());
        run.batches(&mut r, 30, 6);
        merges += run.w.merges();
        assert!(
            run.w.last().base.names.dictionary().is_compressed(),
            "seed {seed}: a merge or rewrite made raw names"
        );
        let last = run.last();
        assert_eq!(check_open(&model.clean_copy(), &run.dumps, last), last);
    }
    assert!(merges > 0, "merges ran: {merges}");
}

/// Under a memory limit, `NamePlace::Auto` keeps the names raw while what stays in RAM fits,
/// and compresses them when it does not.
#[test]
fn auto_compresses_the_names_only_when_the_index_does_not_fit() {
    let model = Model::default();
    let run = Run::create(&model, opts(1 << 20));
    let want = run.dumps[&run.last()].clone();
    for (limit, squeezed) in [(None, false), (Some(1 << 30), false), (Some(1), true)] {
        let opt = StoreOptions {
            memory_limit: limit,
            ..opts(1 << 20)
        };
        let (_store, s) = Store::open_on(Box::new(model.clean_copy()), b"src", opt).unwrap();
        assert_eq!(
            s.base.names.dictionary().is_compressed(),
            squeezed,
            "{limit:?}"
        );
        assert_eq!(dump(&s), want);
    }
}

/// Auto's last rung before the tiny profile (`StoreOptions::pack_to_fit`). A folder-heavy index
/// (a third of its entries folders, as the Windows tree whose 20M index held 533 MB under a
/// 472 MB limit with its rows on disk and its names compressed) opens packed when, laid out
/// so, it would leave less than `MIN_CACHE` of its limit to the page cache, and then holds
/// that much less; it opens plain under a limit it fits as it is, or without the option.
#[test]
fn auto_packs_a_folder_heavy_index_to_leave_its_cache_under_the_limit() {
    use crate::base::{EntryInput, NO_PARENT};
    use crate::budget::{fits, Tag, MIN_CACHE};
    // One shape, not a count of cases: not scaled.
    let k = 1500;
    let mut names: Vec<Vec<u8>> = Vec::new();
    for i in 0..k {
        names.push(format!("pkg-{i}").into_bytes());
        names.push(format!("v{}", i % 7).into_bytes());
        for f in 0..4 {
            names.push(format!("file-{i}-{f}.dll").into_bytes());
        }
    }
    // Per `i`: a folder, a folder in it, and two files in each.
    let mut input = Vec::new();
    for i in 0..k {
        let at = input.len() as u32;
        let n = |j: usize| names[i * 6 + j].as_slice();
        let entry = |parent, name, is_dir| EntryInput {
            parent,
            name,
            is_dir,
            size: 4096 * (i as u64 % 13),
            modified: i as i64,
        };
        input.push(entry(NO_PARENT, n(0), true));
        input.push(entry(at, n(1), true));
        input.push(entry(at, n(2), false));
        input.push(entry(at, n(3), false));
        input.push(entry(at + 1, n(4), false));
        input.push(entry(at + 1, n(5), false));
    }
    assert_eq!(
        input.len() % 2,
        0,
        "an even count: this crate's tests pack odd ones anyway"
    );
    let model = Model::default();
    let base = Arc::new(Base::build(&input, &crate::base::tests::cut(1024, 64)).unwrap());
    drop(Store::create_on(Box::new(model.clone()), b"src", base, opts(1 << 20)).unwrap());
    let open = |limit: Option<u64>, pack_to_fit: bool, packed: bool| {
        let opt = StoreOptions {
            memory_limit: limit,
            rows: RowPlace::Disk,
            names: NamePlace::Compressed,
            pack_to_fit,
            packed,
            ..opts(1 << 20)
        };
        let (store, s) = Store::open_on(Box::new(model.clone()), b"src", opt).unwrap();
        assert!(s.base.rows_on_disk());
        // Charged with the cache of decoded names full, which opening leaves empty.
        let held = store.pager().budget().used(Tag::Resident);
        assert_eq!(held, s.bytes_when_full());
        assert!(held > s.bytes().total() as u64);
        (s.base.is_packed(), held, dump(&s))
    };
    let (packed, plain, want) = open(None, true, false);
    assert!(!packed, "no limit, nothing to fit");
    let (packed, small, got) = open(None, false, true);
    assert!(packed && got == want);
    assert!(small < plain, "packing saves: {small} of {plain}");
    // What opening reads alone fits, but not once queries have filled the cache of decoded
    // names: packed, as the engine would otherwise take the tiny profile for it later.
    let model_plain = {
        let opt = StoreOptions {
            rows: RowPlace::Disk,
            names: NamePlace::Compressed,
            ..opts(1 << 20)
        };
        let (_store, s) = Store::open_on(Box::new(model.clone()), b"src", opt).unwrap();
        s.bytes().total() as u64
    };
    let limit = model_plain + MIN_CACHE + (plain - model_plain) / 2;
    assert!(fits(model_plain, true, limit) && !fits(plain, true, limit));
    let (packed, held, _) = open(Some(limit), true, false);
    assert!(packed && fits(held, true, limit), "{held} of {limit}");

    // Between the two: packed to fit, with the cache's room left.
    let limit = small + MIN_CACHE + (plain - small) / 2;
    assert!(!fits(plain, true, limit) && fits(small, true, limit));
    let (packed, held, got) = open(Some(limit), true, false);
    assert!(packed, "{held} of {limit}");
    assert!(fits(held, true, limit), "{held} + {MIN_CACHE} > {limit}");
    assert_eq!(got, want);
    // Not asked to, it opens over: what the option is for.
    let (packed, held, _) = open(Some(limit), false, false);
    assert!(!packed && !fits(held, true, limit));
    // A limit it fits plain: its directory, read packed in case it had to be, is unpacked, so
    // it holds what it holds with no limit.
    let (packed, held, got) = open(Some(plain + MIN_CACHE), true, false);
    assert!(!packed);
    assert_eq!(held, plain, "the directory unpacked");
    assert_eq!(got, want);
}

// One test per kind of saved index, so the test threads run the two side by side: as one test
// this was 105 s of the optimized unit tests' 154 s (2026-12-06). Each half now holds 66-80 MB
// (150-190 MB before the disk model forgot removed files) and takes about 14 s alone.
#[test]
fn a_crash_at_any_write_opens_a_whole_published_version_no_attrs() {
    a_crash_at_any_write(AttrSet::EMPTY);
}

#[test]
fn a_crash_at_any_write_opens_a_whole_published_version_all_attrs() {
    a_crash_at_any_write(ALL);
}

fn a_crash_at_any_write(attrs: AttrSet) {
    assert!(KINDS.contains(&attrs));
    let mut cases = 0;
    for seed in 1..1 + scaled(19) {
        let mut r = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
        // A dry run counts the writes; the real one stops the disk at a random one of them.
        let probe = Model::default();
        let opt = seeded(seed, 300);
        let mut run = Run::create_with(&probe, opt, attrs);
        run.batches(&mut Rng(seed), 25, 5);
        let total = probe.0.lock().unwrap().ops;
        for _ in 0..8 {
            let stop = r.below(total + 1);
            let model = Model::default();
            model.set_budget(Some(stop));
            let created = Store::create_on(Box::new(model.clone()), b"src", base_with(attrs), opt);
            let (floor, dumps) = match created {
                Ok((store, s)) => {
                    let mut run = Run::start(store, &s);
                    run.batches(&mut Rng(seed), 25, 5);
                    (run.store.saving().checkpoint, run.dumps)
                }
                // The disk stopped before the first checkpoint was whole.
                Err(_) => (
                    0,
                    BTreeMap::from([(0, dump(&Snapshot::new(base_with(attrs))))]),
                ),
            };
            for k in 0..4u64 {
                let mut g = Rng(seed ^ k << 32 | 1);
                let after = model.crash(&mut |n| g.below(n));
                match Store::open_on(Box::new(after.clone()), b"src", opts(300)) {
                    Err(OpenError::Missing) => assert_eq!(floor, 0, "seed {seed} stop {stop}"),
                    Err(e) => panic!("{attrs:?} seed {seed} stop {stop}: {e}"),
                    Ok(_) => {
                        check_open(&after, &dumps, floor);
                    }
                }
                cases += 1;
            }
        }
    }
    assert!(cases >= 32 * scaled(19).min(10));
}

#[test]
fn a_full_disk_never_stops_the_writer_and_loses_only_a_suffix() {
    for attrs in KINDS {
        a_full_disk(attrs);
    }
}

fn a_full_disk(attrs: AttrSet) {
    for seed in 1..1 + scaled(29) {
        let mut r = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
        let model = Model::default();
        let mut run = Run::create_with(&model, seeded(seed, 400), attrs);
        run.batches(&mut r, 10, 5);
        model.set_budget(Some(r.below(20)));
        run.batches(&mut r, 10, 5);
        assert!(run.store.saving().error.is_some() || run.store.saving().version == run.last());
        // Space comes back: the next batch saves a checkpoint and everything is there again.
        model.set_budget(None);
        run.batches(&mut r, 3, 5);
        let last = run.last();
        if run.store.saving().version == last {
            assert_eq!(check_open(&model.clean_copy(), &run.dumps, last), last);
        } else {
            check_open(&model.clean_copy(), &run.dumps, 0);
        }
    }
}

#[test]
fn damaged_files_are_refused_or_read_whole_never_a_panic_no_attrs() {
    damaged_files(AttrSet::EMPTY);
}

#[test]
fn damaged_files_are_refused_or_read_whole_never_a_panic_all_attrs() {
    damaged_files(ALL);
}

fn damaged_files(attrs: AttrSet) {
    let model = Model::default();
    let mut run = Run::create_with(&model, opts(1 << 20), attrs);
    run.batches(&mut Rng(7), 20, 5);
    let names = model.names();
    let mut r = Rng(99);
    let mut refused = 0;
    for name in names.iter().filter(|n| n.as_str() != LOCK) {
        let len = model.clone().read(name).unwrap().len();
        for _ in 0..60 {
            let copy = model.clean_copy();
            let i = r.below(len);
            let bit = r.below(8);
            copy.poke(name, |d| d[i] ^= 1 << bit);
            match Store::open_on(Box::new(copy.clone()), b"src", opts(1 << 20)) {
                Ok(_) => {
                    // Only damage to the log's tail can still open, as an earlier version.
                    assert!(
                        name.starts_with("log-"),
                        "{attrs:?}: {name} byte {i} went unnoticed"
                    );
                    check_open(&copy, &run.dumps, 0);
                }
                Err(OpenError::Damaged(_)) | Err(OpenError::Incompatible(_)) => refused += 1,
                Err(e) => panic!("{attrs:?}: {name}: {e}"),
            }
        }
    }
    assert!(refused > 0);
}

#[test]
fn a_file_cut_short_is_refused() {
    for attrs in KINDS {
        a_file_cut_short(attrs);
    }
}

fn a_file_cut_short(attrs: AttrSet) {
    let model = Model::default();
    let mut run = Run::create_with(&model, opts(1 << 20), attrs);
    run.batches(&mut Rng(3), 10, 5);
    for name in model.names() {
        if name.starts_with("log-") || name == LOCK {
            continue;
        }
        let len = model.clone().read(&name).unwrap().len();
        for cut in [0, 1, 31, 32, len / 2, len - 1] {
            let copy = model.clean_copy();
            copy.poke(&name, |d| d.truncate(cut));
            assert!(
                Store::open_on(Box::new(copy), b"src", opts(1)).is_err(),
                "{attrs:?}: {name} cut at {cut}"
            );
        }
    }
}

/// After a clean end nothing is written to open: a start waits for the disk only to read. The
/// batches that follow go to the log that was there, and a crash then loses none that was synced.
#[test]
fn opening_after_a_clean_end_writes_nothing_and_goes_on_with_the_log() {
    // Packed as it is opened, there is no more to write: what is on disk is the same.
    let kinds = KINDS.into_iter().flat_map(|k| [(k, false), (k, true)]);
    for (seed, (attrs, packed)) in kinds.enumerate() {
        let model = Model::default();
        let mut r = Rng(21 + seed as u64);
        let opt = || StoreOptions {
            packed,
            ..opts(1 << 20)
        };
        let mut run = Run::create_with(&model, opt(), attrs);
        run.batches(&mut r, 10, 5);
        let s = run.w.last().clone();
        run.store.finish(&s).unwrap();
        let files = |m: &Model| {
            let names = m.names();
            let read = |n: String| (m.clone().read(&n).unwrap(), n);
            names.into_iter().map(read).collect::<Vec<_>>()
        };
        let before = files(&model);
        // No room for a single write.
        model.0.lock().unwrap().budget = Some(0);
        model.0.lock().unwrap().only_room = true;
        let (store, s) = Store::open_on(Box::new(model.clone()), b"src", opt()).unwrap();
        assert_eq!(s.base.is_packed(), packed);
        assert_eq!(store.saving().error, None);
        assert_eq!(dump(&s), run.dumps[&run.last()]);
        assert_eq!(files(&model), before);
        model.0.lock().unwrap().budget = None;

        // Only logged batches, which a checkpoint would hide.
        let mut run = Run::start(store, &s);
        for _ in 0..4 {
            change(&mut run.w, &mut r, &mut run.folders);
            if let Some(s) = run.w.publish() {
                run.store.save(&s, &run.w.take_journal());
                run.dumps.insert(s.version, dump(&s));
            }
        }
        run.store.sync();
        let last = run.last();
        assert!(last > s.version);
        assert_eq!(run.store.saving().checkpoint, s.version, "all in the log");
        assert_eq!(check_open(&model.clean_copy(), &run.dumps, last), last);
    }
}

#[test]
fn opening_removes_what_a_crash_left_and_the_replayed_log() {
    let model = Model::default();
    let mut run = Run::create(&model, opts(1 << 20));
    run.batches(&mut Rng(11), 10, 5);
    let mut m = model.clone();
    m.write_synced("seg-00000000000000ff.dz", b"left over")
        .unwrap();
    m.write_synced("delta-0000000000000077.dz.tmp", b"left over")
        .unwrap();
    m.write_synced("notes.txt", b"not ours").unwrap();
    let (_store, s) = Store::open_on(Box::new(model.clone()), b"src", opts(1)).unwrap();
    assert_eq!(s.version, run.last());
    let names = model.names();
    assert!(names.contains(&"notes.txt".to_string()));
    assert!(!names
        .iter()
        .any(|n| n.ends_with(".tmp") || n.contains("00ff")));
    let logs: Vec<_> = names.iter().filter(|n| n.starts_with("log-")).collect();
    assert_eq!(logs.len(), 1, "{names:?}");
    assert_eq!(
        names.iter().filter(|n| n.starts_with("delta-")).count(),
        1,
        "{names:?}"
    );
}

/// Another program holds the old files open, so that a checkpoint cannot remove them: the save
/// has succeeded all the same, the next batches go to its log, and the files go once they can.
#[test]
fn files_that_cannot_be_removed_do_not_fail_a_save() {
    let model = Model::default();
    let mut run = Run::create(&model, opts(1 << 20));
    run.batches(&mut Rng(11), 3, 5);
    model.0.lock().unwrap().held = true;
    let s = run.w.last().clone();
    run.store.checkpoint(&s).unwrap();
    let mut r = Rng(12);
    for _ in 0..3 {
        change(&mut run.w, &mut r, &mut run.folders);
        if let Some(s) = run.w.publish() {
            run.store.save(&s, &run.w.take_journal());
            run.dumps.insert(s.version, dump(&s));
        }
    }
    let saving = run.store.saving();
    assert_eq!((saving.error.as_ref(), saving.version), (None, run.last()));
    assert!(
        saving.checkpoint < run.last(),
        "the batches went to the log"
    );
    let logs = |m: &Model| m.names().iter().filter(|n| n.starts_with("log-")).count();
    assert!(logs(&model) > 1, "{:?}", model.names());
    model.0.lock().unwrap().held = false;
    let last = run.last();
    assert_eq!(check_open(&model, &run.dumps, last), last);
    assert_eq!(logs(&model), 1, "{:?}", model.names());
}

#[test]
fn the_real_folder_locks_and_reads_alongside() {
    let dir = testkit::TempDir::new();
    assert!(matches!(
        Store::open(&dir, b"src", StoreOptions::default()),
        Err(OpenError::Missing)
    ));
    let (mut store, s) = Store::create(&dir, b"src", base(), StoreOptions::default()).unwrap();
    assert!(matches!(
        Store::open(&dir, b"src", StoreOptions::default()),
        Err(OpenError::Locked)
    ));
    let mut w = Writer::new(&s, WriterOptions::default());
    w.keep_journal(true);
    let docs = w.resolve(&[b"docs"]).unwrap();
    w.put_file(docs, b"fresh.txt", 3, 4).unwrap();
    let s1 = w.publish().unwrap();
    store.save(&s1, &w.take_journal());
    store.sync();
    // A second reader sees the logged batch without the lock.
    let r = Store::open_read(&dir, b"src").unwrap();
    assert_eq!(dump(&r), dump(&s1));
    store.close(&s1).unwrap();
    let (_store, s2) = Store::open(&dir, b"src", StoreOptions::default()).unwrap();
    assert_eq!(dump(&s2), dump(&s1));
    assert_eq!(s2.version, s1.version);
}

#[test]
fn the_writer_thread_saves_every_batch_and_reports_restarts() {
    use crate::cell::{Cell, CellKind};
    use crate::thread::{spawn_saved, ThreadOptions};
    let model = Model::default();
    let (store, s) =
        Store::create_on(Box::new(model.clone()), b"src", base(), opts(1 << 20)).unwrap();
    let (publisher, cell) = Cell::new(s.clone(), s.version, 4, CellKind::Mutex);
    let w = Writer::new(&s, WriterOptions::default());
    let (feed, handle) = spawn_saved(w, publisher, store, ThreadOptions::default());
    for i in 0..20u64 {
        feed.send(Box::new(move |w: &mut Writer| {
            w.put_file(ROOT, format!("f{i}").as_bytes(), i, 0).unwrap();
        }))
        .unwrap();
    }
    feed.send(Box::new(|_: &mut Writer| panic!("an item that fails")))
        .unwrap();
    feed.send(Box::new(|w: &mut Writer| {
        w.put_file(ROOT, b"after", 1, 1).unwrap();
    }))
    .unwrap();
    // Wait for the queue to drain, then end the thread.
    let t = Instant::now();
    let reader = Cell::reader(&cell).unwrap();
    while reader.pin().lookup(ROOT, b"after").is_none() {
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", feed.status());
        std::thread::yield_now();
    }
    let st = feed.status();
    drop(feed);
    let (w, _store) = handle.join().unwrap();
    assert_eq!(st.restarts, 1);
    assert!(st.restarted_from <= w.last().version);
    assert_eq!(st.saving.unwrap().version, w.last().version);
    assert_eq!(reader.pin().version, w.last().version);
    let (_s2, s2) = Store::open_on(Box::new(model.clone()), b"src", opts(1)).unwrap();
    assert_eq!(dump(&s2), dump(w.last()));
    assert!(s2.lookup(ROOT, b"after").is_some());
}

/// A writer thread with a store on `model` whose merges write a segment a part and wait for
/// readers however long they take, and a merge of `sample` that has written its first part and
/// waits: for `held`, a snapshot from before it.
#[allow(clippy::type_complexity)]
fn waiting_merge(
    model: &Model,
) -> (
    crate::Feed,
    std::thread::JoinHandle<(Writer, Store)>,
    Arc<crate::Cell<Snapshot>>,
    Arc<Snapshot>,
) {
    let (store, s) =
        Store::create_on(Box::new(model.clone()), b"src", base(), opts(1 << 20)).unwrap();
    let (publisher, cell) = crate::Cell::new(s.clone(), 0, 4, crate::CellKind::Mutex);
    let one = WriterOptions {
        merge_rows: 2,
        merge_segments: 1,
        ..WriterOptions::default()
    };
    let opt = crate::ThreadOptions {
        merge_wait: Duration::from_secs(3600),
        ..crate::ThreadOptions::default()
    };
    let (feed, handle) = crate::spawn_saved(Writer::new(&s, one), publisher, store, opt);
    // A change in the first segment and one in the last.
    feed.send(Box::new(|w: &mut Writer| {
        w.put_file(ROOT, b"first", 1, 1).unwrap();
        w.put_file(last_folder(w), b"last", 1, 1).unwrap();
    }))
    .unwrap();
    let t = Instant::now();
    while cell.version() < 2 {
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", feed.status());
        std::thread::yield_now();
    }
    (feed, handle, cell, s)
}

/// The last folder in tree order.
fn last_folder(w: &Writer) -> FolderId {
    *crate::sizes::in_tree_order(&w.last().view())
        .last()
        .unwrap()
}

/// A thread that ends part-way through a merge saves the index as it is then.
#[test]
fn closing_part_way_through_a_merge_saves_the_index_as_it_is() {
    let model = Model::default();
    let (feed, handle, _cell, held) = waiting_merge(&model);
    drop(feed);
    let (w, store) = handle.join().unwrap();
    assert!(w.merging(), "the last part was not written");
    assert_eq!(held.version(), 0);
    assert_eq!(store.saving().checkpoint, w.last().version);
    let (_store, s) = Store::open_on(Box::new(model.clone()), b"src", opts(1)).unwrap();
    assert_eq!(dump(&s), dump(w.last()));
    assert!(s.runs.iter().any(|(run, _)| run.len() > 0), "part-way");
}

/// When changes between the parts of a merge leave it nothing more to write, what its parts
/// wrote is saved then, not at some later checkpoint.
#[test]
fn a_merge_that_runs_out_of_changes_is_saved() {
    let model = Model::default();
    let (feed, handle, cell, held) = waiting_merge(&model);
    assert_eq!(feed.status().saving.unwrap().checkpoint, 0);
    feed.send(Box::new(|w: &mut Writer| {
        w.remove(last_folder(w), b"last");
    }))
    .unwrap();
    let t = Instant::now();
    while cell.version() < 3 {
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", feed.status());
        std::thread::yield_now();
    }
    drop(held);
    while feed.status().saving.unwrap().checkpoint < 3 {
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", feed.status());
        std::thread::yield_now();
    }
    drop(feed);
    let (w, _store) = handle.join().unwrap();
    assert!(!w.merging());
    assert_eq!(w.last().version, 3, "nothing was published for it");
}

/// With the rows on disk, a first index and the segments merges write go to disk once saved,
/// and read as they did in RAM.
#[test]
fn saved_segments_move_to_disk_and_read_as_in_ram() {
    use crate::cell::{Cell, CellKind};
    use crate::thread::{spawn_saved, ThreadOptions};
    let on_disk = |s: &Snapshot| {
        s.base
            .segments
            .iter()
            .all(|g| g.rows() == 0 || g.name_ids.on_disk())
    };
    let model = Model::default();
    let (store, s) =
        Store::create_on(Box::new(model.clone()), b"src", base(), paged(1 << 20)).unwrap();
    let (_ram_store, in_ram) =
        Store::create_on(Box::new(Model::default()), b"src", base(), opts(1 << 20)).unwrap();
    assert!(on_disk(&s), "a first index under RowPlace::Disk");
    assert_eq!(dump(&s), dump(&in_ram));
    let pager = store.pager().clone();
    let (publisher, cell) = Cell::new(s.clone(), s.version, 4, CellKind::Mutex);
    let w = Writer::new(
        &s,
        WriterOptions {
            merge_rows: 3,
            ..WriterOptions::default()
        },
    );
    let (feed, handle) = spawn_saved(w, publisher, store, ThreadOptions::default());
    for i in 0..12u64 {
        feed.send(Box::new(move |w: &mut Writer| {
            w.put_file(ROOT, format!("m{i}").as_bytes(), i, 0).unwrap();
        }))
        .unwrap();
    }
    let reader = Cell::reader(&cell).unwrap();
    let t = Instant::now();
    while reader.pin().lookup(ROOT, b"m11").is_none() {
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", feed.status());
        std::thread::yield_now();
    }
    drop(feed);
    let (w, _store) = handle.join().unwrap();
    assert!(w.merges() > 0, "merges ran");
    assert!(on_disk(w.last()), "merged segments moved to disk");
    assert!(on_disk(&reader.pin()), "and readers were handed them");
    let (_s2, s2) = Store::open_on(Box::new(model.clone()), b"src", opts(1)).unwrap();
    assert_eq!(dump(&s2), dump(w.last()));
    assert!(!pager.stats().damaged);
}

/// A store holding its index compressed, on disk or packed writes the files one holding it plain
/// writes, with optional attributes and without, for an index large enough that every section
/// is written in several pieces. Compressed names add their pages.
#[test]
fn the_files_do_not_depend_on_how_the_index_is_held() {
    use super::file::{Kind, Parsed};
    use crate::first::FirstIndex;
    let mut f = FirstIndex::new();
    let mut r = Rng(0x57AE_A3ED);
    let mut folders = vec![ROOT];
    for i in 0..scaled(60_000) {
        let parent = folders[r.below(folders.len())];
        let name = format!(
            "{}-{i}.{}",
            r.below(1 << 20),
            ["txt", "jpg", "rs"][r.below(3)]
        );
        if r.below(8) == 0 {
            folders.push(f.add_folder(parent, name.as_bytes(), i as i64).unwrap());
        } else {
            f.add_file(parent, name.as_bytes(), r.below(1 << 30) as u64, i as i64)
                .unwrap();
        }
    }
    let big = f.snapshot(&BuildOptions::default()).unwrap().base.clone();
    let packed = |o: StoreOptions| StoreOptions { packed: true, ..o };
    for b in [base_with(AttrSet::EMPTY), base_with(ALL), big] {
        let held = |opt| {
            let (_st, s) =
                Store::create_on(Box::new(Model::default()), b"src", b.clone(), opt).unwrap();
            let segments: Vec<_> = s
                .base
                .segments
                .iter()
                .map(|g| parts::write_segment(g))
                .collect();
            let names = parts::write_names(&s.base.names);
            (names, parts::write_tree(&s.base), segments)
        };
        let plain = held(opts(1 << 20));
        let plain_names = Parsed::parse(&plain.0, Kind::Names).unwrap();
        for opt in [
            compressed(1 << 20),
            packed(opts(1 << 20)),
            packed(compressed(1 << 20)),
        ] {
            let (names, tree, segments) = held(opt);
            assert!(tree == plain.1);
            assert!(segments == plain.2);
            let names = Parsed::parse(&names, Kind::Names).unwrap();
            for &(id, bytes) in plain_names.sections() {
                assert!(names.bytes(id).unwrap() == bytes, "section {id}");
            }
        }
    }
}

/// A first index's snapshot handed to the save keeps its folders' listed times, with its rows
/// moved to disk; and comes back whole, listed times and version kept, when it cannot be saved.
#[test]
fn a_handed_over_first_index_keeps_its_listed_times() {
    use crate::first::FirstIndex;
    let dir = testkit::TempDir::new();
    let mut f = FirstIndex::new();
    let d = f.add_folder(ROOT, b"share", 0).unwrap();
    for i in 0..50 {
        f.add_file(d, format!("f{i}").as_bytes(), i, 0).unwrap();
    }
    let mut s = f.snapshot(&BuildOptions::default()).unwrap();
    s.set_listed(d, Some(42));
    let version = s.version;
    let s = Arc::new(s);
    let (holder, _) = Store::create(&dir, b"t", s.base.clone(), StoreOptions::default()).unwrap();
    let back = match Store::create_from(&dir, b"t", s, paged(1 << 20)) {
        Err((OpenError::Locked, back)) => back,
        Err((e, _)) => panic!("{e}"),
        Ok(_) => panic!("the folder is locked"),
    };
    assert_eq!((back.listed(d), back.version), (Some(42), version));
    drop(holder);
    let (_st, saved) = match Store::create_from(&dir, b"t", back, paged(1 << 20)) {
        Ok(x) => x,
        Err((e, _)) => panic!("{e}"),
    };
    assert_eq!(saved.listed(d), Some(42));
    assert!(saved
        .base
        .segments
        .iter()
        .all(|g| g.rows() == 0 || g.name_ids.on_disk()));
    assert!(saved.lookup(d, b"f7").is_some());
}

/// Listed times and the full listing are saved with a checkpoint and read back by folder ID; a
/// folder the log removes takes its time with it; a full listing set alone publishes and is
/// saved; and closing saves a full listing the last checkpoint does not hold.
#[test]
fn listed_times_and_the_full_listing_are_saved() {
    use crate::FullListing;
    let model = Model::default();
    let (mut st, s) =
        Store::create_on(Box::new(model.clone()), b"src", base(), opts(1 << 20)).unwrap();
    let folders: Vec<FolderId> = s
        .children(ROOT)
        .unwrap()
        .iter()
        .filter_map(|&h| s.entry(h).unwrap().folder)
        .collect();
    let (d, e) = (folders[0], folders[1]);
    let full = |began| {
        Some(FullListing {
            began,
            settings: 0xfeed_beef_0000_0001,
        })
    };
    let mut w = Writer::new(&s, WriterOptions::default());
    w.set_listed(d, Some(100));
    w.set_listed(e, Some(200));
    assert!(!w.has_unpublished(), "a listed time alone does not publish");
    w.set_full_listing(full(-7));
    let s1 = w.publish().expect("a full listing publishes");
    st.save(&s1, &w.take_journal());
    assert_eq!(
        st.saving().checkpoint,
        s1.version,
        "never logged, so a checkpoint"
    );
    drop((w, st));
    let (st, s2) = Store::open_on(Box::new(model.clone()), b"src", opts(1 << 20)).unwrap();
    assert_eq!((s2.listed(d), s2.listed(e)), (Some(100), Some(200)));
    assert_eq!(s2.full_listing(), full(-7));
    assert_eq!(s2.version, s1.version);
    // A logged removal drops the folder's time; a time set since the checkpoint is lost, which
    // only means listing again.
    let mut st = st;
    let mut w = Writer::new(&s2, WriterOptions::default());
    w.keep_journal(true);
    let hit = s2.children(ROOT).unwrap()[0];
    assert_eq!(s2.entry(hit).unwrap().folder, Some(d));
    let name = s2.entry(hit).unwrap().name.to_vec();
    w.remove(ROOT, &name);
    w.set_listed(e, Some(300));
    let s3 = w.publish().unwrap();
    st.save(&s3, &w.take_journal());
    assert!(
        st.saving().checkpoint < s3.version,
        "logged: {:?} {}",
        st.saving(),
        s3.version
    );
    drop((w, st));
    let (st, s4) = Store::open_on(Box::new(model.clone()), b"src", opts(1 << 20)).unwrap();
    assert_eq!(s4.version, s3.version);
    assert_eq!((s4.listed(d), s4.listed(e)), (None, Some(200)));
    assert_eq!(s4.full_listing(), full(-7));
    // Closing saves a full listing the checkpoint lacks, at the same version.
    let mut s5 = (*s4).clone();
    s5.set_full_listing(full(99));
    st.close(&s5).unwrap();
    let (_st, s6) = Store::open_on(Box::new(model.clone()), b"src", opts(1 << 20)).unwrap();
    assert_eq!((s6.version, s6.full_listing()), (s4.version, full(99)));
    assert_eq!(s6.listed(e), Some(200));
}

/// An item that panics drops the changes applied since the last publish, and nothing sends
/// them again: a mark set after that must not be published or saved, since it would claim
/// them. The mark published before stays.
#[test]
fn a_mark_after_a_restart_is_not_saved() {
    use crate::cell::{Cell, CellKind};
    use crate::thread::{spawn_saved, ThreadOptions};
    let model = Model::default();
    let (store, s) =
        Store::create_on(Box::new(model.clone()), b"src", base(), opts(1 << 20)).unwrap();
    let (publisher, cell) = Cell::new(s.clone(), s.version, 4, CellKind::Mutex);
    let w = Writer::new(&s, WriterOptions::default());
    let (feed, handle) = spawn_saved(w, publisher, store, ThreadOptions::default());
    let reader = Cell::reader(&cell).unwrap();
    let wait = |done: &dyn Fn(&Snapshot) -> bool| {
        let t = Instant::now();
        while !done(&reader.pin()) {
            assert!(t.elapsed() < Duration::from_secs(30), "{:?}", feed.status());
            std::thread::yield_now();
        }
    };
    feed.send(Box::new(|w: &mut Writer| {
        w.set_mark(b"before");
    }))
    .unwrap();
    wait(&|s| s.mark() == Some(&b"before"[..]));
    // A change, then a failure in the same item: the change is dropped.
    feed.send(Box::new(|w: &mut Writer| {
        w.put_file(ROOT, b"dropped", 1, 1).unwrap();
        panic!("an item that fails");
    }))
    .unwrap();
    feed.send(Box::new(|w: &mut Writer| {
        w.set_mark(b"after");
        w.put_file(ROOT, b"later", 1, 1).unwrap();
    }))
    .unwrap();
    wait(&|s| s.lookup(ROOT, b"later").is_some());
    let st = feed.status();
    drop(feed);
    let (w, _store) = handle.join().unwrap();
    assert_eq!(st.restarts, 1);
    assert!(w.last().lookup(ROOT, b"dropped").is_none());
    assert_eq!(w.last().mark(), Some(&b"before"[..]));
    let (_s2, s2) = Store::open_on(Box::new(model.clone()), b"src", opts(1)).unwrap();
    assert!(s2.lookup(ROOT, b"dropped").is_none());
    assert_eq!(s2.mark(), Some(&b"before"[..]));
}

#[test]
fn a_directory_longer_than_its_files_is_refused_before_it_is_allocated() {
    let model = Model::default();
    Run::create(&model, opts(1 << 20));
    let mut m = parts::read_manifest(&model.clone().read(MANIFEST).unwrap()).unwrap();
    m.folder_ids = 1 << 26;
    model.poke(MANIFEST, |d| *d = parts::write_manifest(&m));
    assert!(matches!(
        Store::open_on(Box::new(model.clone()), b"src", opts(1)),
        Err(OpenError::Damaged(_))
    ));
}

/// Run `f`, and fail if anything panicked meanwhile on this thread or on a thread the store
/// started for it, even a panic the store caught: `catch_unwind` turns a reader's panic into
/// `Damaged`, which would hide it.
fn without_panics(what: &str, f: impl FnOnce()) {
    use crate::par::panic_watch;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            panic_watch::note();
            previous(info);
        }));
    });
    let panics = Arc::new(AtomicUsize::new(0));
    let before = panic_watch::set(Some(panics.clone()));
    f();
    panic_watch::set(before);
    assert_eq!(
        panics.load(Ordering::Relaxed),
        0,
        "{what}: a reader panicked (caught by the store)"
    );
}

/// The hostile-file law (`store::fuzzing`) as a property: random edits inside the sections of
/// every kind of saved file, with good checksums, open as a valid state or an error.
#[test]
fn crafted_files_open_valid_or_are_refused_never_a_panic() {
    crafted_property(0xA076_1D64_78BD_642F, 400, super::fuzzing::crafted_open);
}

/// The law over the template saved with compressed names: random edits, in the pages among
/// the rest, open as a valid state or an error, and a search before the audit never panics.
#[test]
fn crafted_compressed_names_open_valid_or_are_refused_never_a_panic() {
    crafted_property(
        0x5851_F42D_4C95_7F2D,
        400,
        super::fuzzing::crafted_open_pages,
    );
}

/// Every input the fuzzer found for `crafted_open_pages` and was kept, replayed.
#[test]
fn saved_crafted_page_inputs_still_pass() {
    replay_saved("crafted_open_pages", super::fuzzing::crafted_open_pages);
}

/// Every input the fuzzer found and was kept, replayed.
#[test]
fn saved_crafted_file_inputs_still_pass() {
    replay_saved("crafted_open", super::fuzzing::crafted_open);
}

/// The law over the template that keeps every optional attribute, whose edits also drop and
/// duplicate sections: random inputs.
#[test]
fn crafted_files_with_attributes_open_valid_or_are_refused_never_a_panic() {
    crafted_property(
        0x3C6E_F372_FE94_F82B,
        400,
        super::fuzzing::crafted_open_attrs,
    );
}

/// The law over the tiny profile's file: random edits of its sections, its varints and its
/// 64-bit counts open as an error or a file every search answers, never a panic.
///
/// In two tests that take every other case, so the test threads run them side by side: as one
/// it was the last of the optimized unit tests to finish (34 s of 76, 2026-12-06). Each holds
/// about 20 MB.
#[test]
fn crafted_tiny_files_are_refused_or_searched_never_a_panic_even() {
    crafted_property_share(
        0x9E37_79B9_7F4A_7C15,
        400,
        (0, 2),
        super::fuzzing::crafted_tiny,
    );
}

#[test]
fn crafted_tiny_files_are_refused_or_searched_never_a_panic_odd() {
    crafted_property_share(
        0x9E37_79B9_7F4A_7C15,
        400,
        (1, 2),
        super::fuzzing::crafted_tiny,
    );
}

/// Every input the fuzzer found for `crafted_tiny` and was kept, replayed: among them the
/// cases a review found by hand (`tiny_review_cases`).
#[test]
fn saved_crafted_tiny_inputs_still_pass() {
    replay_saved("crafted_tiny", super::fuzzing::crafted_tiny);
}

/// The crafted tiny files a review found panicking, as `crafted_tiny` inputs: a name's or a
/// path's length varint of `u64::MAX`, a list offset near `u64::MAX`, a gram list's length
/// and page count of `u32::MAX` and its offset near `u64::MAX`, more folders than rows, and no
/// names with rows; and in the blocks of names, a shared length and a suffix length of
/// `u64::MAX`, a count past the block's rows, a block gram's length, count and offset out of
/// range, more block grams than the directory holds, and no block fences. Each is also saved in `fuzz/regressions/crafted_tiny/`.
fn tiny_review_cases() -> Vec<(&'static str, Vec<u8>)> {
    use crate::tiny::format::*;
    let k = |id: u32| id as u8;
    // `[section, op, place, value]`: op 10 a varint of u64::MAX, 11 a 64-bit word (value 0:
    // 0, 3: u64::MAX - 1, 4: u64::MAX), 5 cuts the section at place 0.
    vec![
        ("name_len", vec![k(S_NAMES), 10, NAME_HEAD as u8, 0]),
        ("path_len", vec![k(S_PATHS), 10, 3, 0]),
        ("list_off", vec![k(S_NAMES), 11, 0, 3]),
        ("gram_len_pages", vec![k(S_GRAM_DIR), 11, 16, 4]),
        ("gram_off", vec![k(S_GRAM_DIR), 11, 8, 3]),
        ("dirs_over_rows", vec![k(S_HEAD), 11, (H_DIRS * 8) as u8, 4]),
        ("block_shared", vec![k(S_BLOCKS), 10, BLOCK_HEAD as u8, 0]),
        ("block_len", vec![k(S_BLOCKS), 10, BLOCK_HEAD as u8 + 1, 0]),
        ("block_count", vec![k(S_BLOCKS), 11, 0, 4]),
        ("bgram_len_blocks", vec![k(S_BGRAM_DIR), 11, 16, 4]),
        ("bgram_off", vec![k(S_BGRAM_DIR), 11, 8, 3]),
        ("bgrams_over", vec![k(S_HEAD), 11, (H_BGRAMS * 8) as u8, 4]),
        ("no_block_fences", vec![k(S_BLOCK_FENCES), 5, 0, 0]),
        (
            "no_names",
            vec![
                k(S_HEAD),
                11,
                (H_NAMES * 8) as u8,
                0,
                k(S_NAME_FENCES),
                5,
                0,
                0,
            ],
        ),
    ]
}

#[test]
fn crafted_tiny_review_cases_never_panic() {
    for (name, data) in tiny_review_cases() {
        without_panics(name, || super::fuzzing::crafted_tiny(&data));
    }
    // The saved copies are these inputs.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fuzz/regressions/crafted_tiny");
    for (name, data) in tiny_review_cases() {
        let saved = std::fs::read(dir.join(format!("review-{name}")));
        if std::env::var_os("SAVE_TINY_CASES").is_some() {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("review-{name}")), &data).unwrap();
        } else {
            assert_eq!(saved.ok().as_deref(), Some(&data[..]), "{name} is saved");
        }
    }
}

/// Every input the fuzzer found for `crafted_open_attrs` and was kept, replayed.
#[test]
fn saved_crafted_file_inputs_with_attributes_still_pass() {
    replay_saved("crafted_open_attrs", super::fuzzing::crafted_open_attrs);
}

/// The template of `crafted_open_attrs` has every part its readers read with values in it:
/// the manifest's set, optional segment columns, a delta with run rows and their columns, and
/// logged files and folders with values.
#[test]
fn the_attribute_template_has_every_part() {
    use super::file::{Kind, Parsed};
    let model = super::fuzzing::template_attrs().clean_copy();
    let read = |n: &str| model.clone().read(&file_named(&model, n)).unwrap();
    let manifest = parts::read_manifest(&read(MANIFEST)).unwrap();
    assert_eq!(manifest.opt.attrs, ALL.without(AttrSet::ONLINE));
    let delta = read("delta-");
    let p = Parsed::parse(&delta, Kind::Delta).unwrap();
    for id in [21, 22, 23] {
        assert!(!p.bytes(id).unwrap().is_empty(), "run column {id}");
    }
    assert!(p.bytes(20).is_ok(), "the mark");
    assert!(p
        .bytes(13)
        .unwrap()
        .iter()
        .any(|&f| f & Attrs::FLAG_BITS != 0));
    let seg = read("seg-");
    let p = Parsed::parse(&seg, Kind::Segment).unwrap();
    assert!((30..35).chain(40..45).chain(50..55).all(|id| p.has(id)));
    let log = read("log-");
    let r = log::read(&log, ALL).unwrap();
    let logged = r.batches.iter().flat_map(|b| &b.1);
    assert!(logged
        .clone()
        .any(|c| matches!(c, Change::File { extra, .. } if *extra != Attrs::default())));
    assert!(logged
        .clone()
        .any(|c| matches!(c, Change::Folder { extra, .. } if *extra != Attrs::default())));
}

/// `cases` random inputs, scaled, of up to 24 bytes to `law`.
fn crafted_property(seed: u64, cases: u64, law: fn(&[u8])) {
    crafted_property_share(seed, cases, (0, 1), law);
}

/// `crafted_property`, running only the cases `case % of == share` of the same sequence.
fn crafted_property_share(seed: u64, cases: u64, (share, of): (u64, u64), law: fn(&[u8])) {
    let mut r = Rng(seed);
    for case in 0..scaled(cases) {
        let len = 1 + r.below(24);
        let data: Vec<u8> = (0..len).map(|_| r.below(256) as u8).collect();
        if case % of == share {
            without_panics(&format!("case {case} input {data:?}"), || law(&data));
        }
    }
}

/// Every input saved for the fuzz target `target` to `law`.
fn replay_saved(target: &str, law: fn(&[u8])) {
    for (path, data) in testkit::saved_inputs(target) {
        without_panics(&path.display().to_string(), || law(&data));
    }
}

/// The saved format, pinned: the files a fixed run of batches, merges and checkpoints leaves on
/// disk, the sections of each kind of file, and every byte. A change that means to alter the
/// format raises `FORMAT` and updates this, or, for a derived part that opening can still
/// build from an older file's data, gives the part a new section ID and updates this (the
/// quadgram signatures, section 16); any other change must leave it as it is.
#[test]
fn the_saved_format_is_unchanged() {
    use super::file::{Kind, Parsed};
    let mut r = Rng(0x5EED_F0E3_A71C_0001);
    let model = Model::default();
    let mut run = Run::create(&model, opts(300));
    // Enough batches that the run sets a mark (main's delta section 20, log tag 5) and that
    // there is something to merge.
    run.batches(&mut r, 40, 6);
    // A merge, so merged segments are saved, then changes over it, so the delta has runs.
    let merged = run.w.merge().expect("there is something to merge");
    run.store.save(&merged, &[]);
    run.batches(&mut r, 5, 6);
    let mut disk = model.clean_copy();
    let mut sections: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut all = Vec::new();
    let mut names = disk.list().unwrap();
    names.sort();
    for name in names {
        let file = disk.read(&name).unwrap();
        all.extend_from_slice(name.as_bytes());
        all.extend_from_slice(&file);
        let kind = u32::from_le_bytes(file[8..12].try_into().unwrap());
        let kind = [
            Kind::Manifest,
            Kind::Names,
            Kind::Segment,
            Kind::Delta,
            Kind::Tree,
        ]
        .into_iter()
        .find(|&k| k as u32 == kind);
        if let Some(kind) = kind {
            let mut ids = Parsed::parse(&file, kind)
                .unwrap()
                .sections()
                .iter()
                .map(|s| s.0)
                .collect::<Vec<_>>();
            if kind == Kind::Segment {
                ids = without_list(ids);
            }
            let had = sections.entry(kind as u32).or_insert_with(|| ids.clone());
            assert_eq!(*had, ids, "every {kind:?} file has the same sections");
        }
    }
    let want: BTreeMap<u32, Vec<u32>> = [
        (Kind::Manifest as u32, vec![1, 2, 3, 4, 6]),
        // Section 6, the trigram-only signatures, gave way to 16, written in its place.
        (
            Kind::Names as u32,
            vec![1, 2, 3, 4, 5, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        ),
        (Kind::Tree as u32, (1..=7).collect()),
        (
            Kind::Segment as u32,
            vec![
                1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 20, 21, 22, 23, 24,
            ],
        ),
        (Kind::Delta as u32, (1..=20).collect()),
    ]
    .into_iter()
    .collect();
    assert_eq!(sections, want);
    // Format 2 (4 KiB pages, saved derived parts) with quadgram signatures saves these bytes.
    assert_eq!(
        crate::hash::xxh64(&all),
        0x83F8_81FA_96BC_4DCF,
        "the saved bytes"
    );
}

/// A segment's section IDs without those of its name-to-entries list, which are those of one
/// of its two forms.
fn without_list(mut ids: Vec<u32>) -> Vec<u32> {
    let list: Vec<u32> = ids.iter().copied().filter(|&id| id >= 60).collect();
    assert!(
        list == [60, 61, 62, 64, 65] || list == [60, 63, 64, 65],
        "a list in one form: {list:?}"
    );
    ids.retain(|&id| id < 60);
    ids
}

/// The section IDs of a saved file, by kind.
fn section_ids(file: &[u8], kind: super::file::Kind) -> Vec<u32> {
    super::file::Parsed::parse(file, kind)
        .unwrap()
        .sections()
        .iter()
        .map(|s| s.0)
        .collect()
}

/// Replace a container file's sections with what `f` makes of them, with good checksums, as a
/// crafted file would have them.
fn resection(model: &Model, name: &str, f: impl FnOnce(&mut Vec<(u32, Vec<u8>)>)) {
    use super::file::{Builder, Kind, Parsed};
    model.poke(name, |d| {
        let kind = [
            Kind::Manifest,
            Kind::Segment,
            Kind::Delta,
            Kind::Names,
            Kind::Tree,
        ]
        .into_iter()
        .find(|&k| Parsed::parse(d, k).is_ok())
        .expect("a container file");
        let mut parts: Vec<(u32, Vec<u8>)> = Parsed::parse(d, kind)
            .unwrap()
            .sections()
            .iter()
            .map(|(id, b)| (*id, b.to_vec()))
            .collect();
        f(&mut parts);
        let mut b = Builder::new(kind);
        for (id, data) in parts {
            b.any_bytes(id, data);
        }
        *d = b.finish();
    });
}

/// Format 2's law for what opening no longer checks: a derived part saved beside its data that
/// is not what the data derives, with good checksums and a shape that fits, opens, and the
/// audit reports it. One case per derived part.
#[test]
fn the_audit_flags_a_derived_part_that_does_not_match() {
    let (model, want) = saved_with(AttrSet::EMPTY);
    let open = |m: &Model| Store::open_on(Box::new(m.clone()), b"src", opts(1 << 20));
    let (_, s) = open(&model).unwrap();
    assert_eq!(dump(&s), want);
    assert_eq!(super::audit(&s, &mut || true), Ok(()));
    let mut paused = 0;
    assert_eq!(
        super::audit(&s, &mut || {
            paused += 1;
            paused < 2
        }),
        Err(super::AuditError::Stopped)
    );
    let names = file_named(&model, "names-");
    let seg = file_named(&model, "seg-");
    let tree = file_named(&model, "tree-");
    let u32s = |b: &mut Vec<u8>, i: usize, f: &dyn Fn(u32) -> u32| {
        let v = u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        b[i * 4..i * 4 + 4].copy_from_slice(&f(v).to_le_bytes());
    };
    type Case = (&'static str, String, u32, Box<dyn Fn(&mut Vec<u8>)>);
    let cases: Vec<Case> = vec![
        (
            "an entry count",
            names.clone(),
            2,
            Box::new(move |b| u32s(b, 0, &|v| v + 1)),
        ),
        (
            "a byte count",
            names.clone(),
            5,
            Box::new(|b| b[b'a' as usize * 8] ^= 1),
        ),
        (
            "a signature bit missing",
            names.clone(),
            16,
            Box::new(|b| {
                let i = b.iter().position(|&x| x != 0).unwrap();
                b[i] &= b[i] - 1;
            }),
        ),
        (
            "a one-byte count",
            names.clone(),
            7,
            Box::new(move |b| u32s(b, b'a' as usize, &|v| v + 1)),
        ),
        (
            "a two-byte count",
            names.clone(),
            10,
            Box::new(|b| b[(b'a' as usize * 256 + b'b' as usize) * 8] ^= 2),
        ),
        (
            "a name's extension",
            names.clone(),
            13,
            Box::new(move |b| {
                let i = (0..b.len() / 4)
                    .find(|&i| b[i * 4..i * 4 + 4] != [0xFF; 4])
                    .unwrap();
                u32s(b, i, &|_| u32::MAX);
            }),
        ),
        (
            "an extension's entries",
            names.clone(),
            15,
            Box::new(|b| b[0] ^= 1),
        ),
        (
            "a list's rows in another order",
            seg.clone(),
            65,
            Box::new(|b| {
                let (x, y) = (b[..4].to_vec(), b[4..8].to_vec());
                b[..4].copy_from_slice(&y);
                b[4..8].copy_from_slice(&x);
            }),
        ),
        (
            "a folder's parent",
            tree.clone(),
            3,
            Box::new(move |b| u32s(b, 3, &|v| if v == 0 { 1 } else { 0 })),
        ),
        (
            "a folder count",
            tree.clone(),
            7,
            Box::new(move |b| {
                u32s(b, 0, &|v| v + 1);
            }),
        ),
    ];
    for (what, file, id, f) in cases {
        let m = model.clean_copy();
        resection(&m, &file, |x| {
            let s = &mut x
                .iter_mut()
                .find(|s| s.0 == id)
                .unwrap_or_else(|| panic!("{what}: section {id}"))
                .1;
            f(s);
            if what == "a folder count" {
                // The total follows the counts, so that the shape still fits.
                let meta = &mut x.iter_mut().find(|s| s.0 == 1).unwrap().1;
                u32s(meta, 2, &|v| v + 1);
            }
        });
        match open(&m) {
            Ok((_, s)) => assert!(
                matches!(
                    super::audit(&s, &mut || true),
                    Err(super::AuditError::Damaged(_))
                ),
                "{what}: the audit passed"
            ),
            Err(e) => panic!("{what}: refused at opening ({e}), which checks only the shape"),
        }
    }
}

/// A folder's name in the base's own directory is checked against its row, also where the
/// changes over the base hold the right one: a search with the rows on disk reads the base's.
#[test]
fn the_audit_flags_a_wrong_name_in_the_directory_of_the_base() {
    let mut base = Base::build(&sample(), &tiny()).unwrap();
    let tree = base.tree.clone();
    let id = (1..tree.dir.ids())
        .find(|&f| tree.dir.get(f).is_some())
        .unwrap();
    let e = tree.dir.get(id).unwrap();
    let name = (e.name + 1) % base.names.dictionary().names() as u32;
    base.tree.dir.set(id, crate::tree::DirEntry { name, ..e });
    let mut s = Snapshot::new(Arc::new(base));
    s.tree = tree;
    let model = Model::default();
    let mut store = Store::empty(Box::new(model.clone()), b"src", opts(1 << 20));
    store.checkpoint(&s).unwrap();
    for opt in [opts(1 << 20), paged(1 << 20)] {
        let (_store, s) = Store::open_on(Box::new(model.clean_copy()), b"src", opt).unwrap();
        assert!(matches!(
            audit(&s, &mut || true),
            Err(super::AuditError::Damaged(_))
        ));
    }
}

/// A names file from before quadgram signatures (section 6, trigram rows only, and no section
/// 16) opens with its signatures built from the names, and the audit passes.
#[test]
fn a_names_file_with_trigram_only_signatures_opens_and_builds_them() {
    let (model, want) = saved_with(AttrSet::EMPTY);
    let names = file_named(&model, "names-");
    resection(&model, &names, |x| {
        let k = x.iter().position(|s| s.0 == 16).expect("section 16");
        let (_, mut rows) = x.remove(k);
        // The trigram rows are the first half.
        rows.truncate(rows.len() / 2);
        x.insert(k.min(5), (6, rows));
        x.sort_by_key(|s| s.0);
    });
    let (_, s) = Store::open_on(Box::new(model.clone()), b"src", opts(1 << 20)).unwrap();
    assert_eq!(dump(&s), want);
    assert_eq!(super::audit(&s, &mut || true), Ok(()));
}

/// A store keeping `attrs` whose files have every part: segments, a delta with run rows (with
/// known values), and its manifest. Nothing in its log.
fn saved_with(attrs: AttrSet) -> (Model, Dump) {
    let model = Model::default();
    let mut run = Run::create_with(&model, opts(1 << 20), attrs);
    let mut r = Rng(0xC0FF_EE11);
    run.batches(&mut r, 6, 5);
    // Values every row of the run keeps, flags included, so that each column holds some.
    let v = Attrs {
        created: 12,
        accessed: -4,
        owner: 501,
        flags: Attrs::HIDDEN | Attrs::READONLY,
    };
    run.w
        .put_file_with(ROOT, b"kept.txt", 5, 6, &v)
        .expect("a file is put");
    let s = run.w.publish().expect("a change");
    run.store.checkpoint(&s).unwrap();
    assert!(!s.runs.is_empty(), "the delta has run rows");
    (model.clean_copy(), dump(&s))
}

fn file_named(model: &Model, prefix: &str) -> String {
    model
        .names()
        .into_iter()
        .find(|n| n.starts_with(prefix))
        .expect("a file of the kind")
}

#[test]
fn a_store_saves_and_opens_its_attributes() {
    use super::file::Kind;
    for attrs in (0..32).map(|b| AttrSet::from_bits(b).unwrap()) {
        let (model, want) = saved_with(attrs);
        let (_store, s) = Store::open_on(Box::new(model.clone()), b"src", opts(1)).unwrap();
        assert_eq!(s.attrs(), attrs);
        assert_eq!(dump(&s), want, "{attrs:?}");
        let kept = s.lookup(ROOT, b"kept.txt").unwrap();
        let e = s.entry(kept).unwrap();
        assert_eq!(
            e.extra,
            Attrs {
                created: 12,
                accessed: -4,
                owner: 501,
                flags: Attrs::HIDDEN | Attrs::READONLY,
            }
            .kept(attrs)
        );
        // A section for exactly what the index keeps, in every file.
        let on = |a: AttrSet| attrs.contains(a);
        let read = |p: &str| model.clone().read(&file_named(&model, p)).unwrap();
        let mut manifest = vec![1, 2, 3, 4, 6];
        if !attrs.is_empty() {
            manifest.insert(4, 5);
        }
        assert_eq!(section_ids(&read(MANIFEST), Kind::Manifest), manifest);
        let mut segment = vec![
            1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 20, 21, 22, 23, 24,
        ];
        for (a, at) in [
            (AttrSet::CREATED, 30),
            (AttrSet::ACCESSED, 40),
            (AttrSet::OWNER, 50),
        ] {
            if on(a) {
                segment.extend(at..at + 5);
            }
        }
        for name in model.names().iter().filter(|n| n.starts_with("seg-")) {
            let file = model.clone().read(name).unwrap();
            assert_eq!(
                without_list(section_ids(&file, Kind::Segment)),
                segment,
                "{attrs:?}"
            );
        }
        let mut delta: Vec<u32> = (1..=19).collect();
        // The mark (20), when one was set, then the run's optional columns.
        if s.mark().is_some() {
            delta.push(20);
        }
        for (a, id) in [
            (AttrSet::CREATED, 21),
            (AttrSet::ACCESSED, 22),
            (AttrSet::OWNER, 23),
        ] {
            if on(a) {
                delta.push(id);
            }
        }
        assert_eq!(section_ids(&read("delta-"), Kind::Delta), delta);
    }
}

#[test]
fn the_log_replays_the_attributes() {
    for attrs in [ALL, AttrSet::ACCESSED, AttrSet::FLAGS] {
        let model = Model::default();
        let mut run = Run::create_with(&model, opts(1 << 20), attrs);
        run.batches(&mut Rng(0x106), 12, 5);
        // Batches after the checkpoint, logged only, with values of every kind.
        let before = run.store.saving().checkpoint;
        let mut r = Rng(0x107);
        let docs = run.w.resolve(&[b"docs"]).unwrap();
        for i in 0..20u64 {
            let v = values(&mut r);
            let name = format!("f{}", i % 7);
            run.w
                .put_file_with(docs, name.as_bytes(), i, 1, &v)
                .unwrap();
            if i % 3 == 0 {
                let f = run
                    .w
                    .put_folder_with(ROOT, b"d", 2, &values(&mut r))
                    .unwrap();
                run.w
                    .put_file_with(f, b"in", i, 3, &values(&mut r))
                    .unwrap();
            }
            if i % 4 == 3 {
                let s = run.w.publish().unwrap();
                let changes = run.w.take_journal();
                run.store.save(&s, &changes);
                run.dumps.insert(s.version, dump(&s));
            }
        }
        assert_eq!(
            run.store.saving().checkpoint,
            before,
            "nothing checkpointed since"
        );
        let last = run.last();
        assert!(last > before);
        // Opening replays the log: the last version, values and all.
        assert_eq!(check_open(&model.clean_copy(), &run.dumps, last), last);
        let s = run.w.last();
        let known = s
            .children(docs)
            .unwrap()
            .into_iter()
            .filter(|&h| s.entry(h).unwrap().extra != Attrs::default())
            .count();
        assert!(known > 0, "{attrs:?}: some values are known");
    }
}

/// Plan commit 4's law, on the files: each optional section is there exactly when the
/// manifest's set keeps it, with the right length; the flags have only the bits it allows.
/// Anything else is `Damaged`, when opening or by the audit.
#[test]
fn a_missing_unexpected_or_wrong_attribute_section_is_refused() {
    let opens = |m: &Model| Store::open_on(Box::new(m.clone()), b"src", opts(1 << 20));
    let refused = |m: &Model, what: &str| match opens(m) {
        Err(OpenError::Damaged(_)) => {}
        Err(e) => panic!("{what}: {e}"),
        Ok((_, s)) => match super::audit(&s, &mut || true) {
            Err(super::AuditError::Damaged(_)) => {}
            r => panic!("{what}: opened and audited: {r:?}"),
        },
    };
    let copy = |x: &mut Vec<(u32, Vec<u8>)>, from: u32, to: u32| {
        let b = x.iter().find(|s| s.0 == from).unwrap().1.clone();
        x.push((to, b));
    };
    let drop_ids =
        |x: &mut Vec<(u32, Vec<u8>)>, ids: std::ops::Range<u32>| x.retain(|s| !ids.contains(&s.0));
    let edit = |x: &mut Vec<(u32, Vec<u8>)>, id: u32, f: &dyn Fn(&mut Vec<u8>)| {
        f(&mut x.iter_mut().find(|s| s.0 == id).unwrap().1)
    };

    // Created and owner kept; accessed and flags not.
    let some = AttrSet::CREATED.union(AttrSet::OWNER);
    let (model, want) = saved_with(some);
    assert_eq!(dump(&opens(&model).unwrap().1), want);
    let seg = file_named(&model, "seg-");
    let delta = file_named(&model, "delta-");
    type Case = (&'static str, String, Box<dyn Fn(&mut Vec<(u32, Vec<u8>)>)>);
    let cases: Vec<Case> = vec![
        (
            "a segment without its created column",
            seg.clone(),
            Box::new(move |x| drop_ids(x, 30..35)),
        ),
        (
            "a segment without one part of a column",
            seg.clone(),
            Box::new(move |x| drop_ids(x, 52..53)),
        ),
        (
            "a segment with an accessed column",
            seg.clone(),
            Box::new(move |x| {
                for k in 0..5 {
                    copy(x, 30 + k, 40 + k);
                }
            }),
        ),
        (
            "a segment with one part of an accessed column",
            seg.clone(),
            Box::new(move |x| copy(x, 30, 40)),
        ),
        (
            "a created column of the wrong length",
            seg.clone(),
            Box::new(move |x| {
                edit(x, 30, &|b| b.truncate(b.len() - 8));
                edit(x, 31, &|b| b.truncate(b.len() - 8));
                edit(x, 32, &|b| b.truncate(b.len() - 1));
            }),
        ),
        (
            "an owner column of no data",
            seg.clone(),
            Box::new(move |x| edit(x, 54, &|b| b.clear())),
        ),
        (
            "a segment row with a flag while flags are not kept",
            seg.clone(),
            Box::new(move |x| edit(x, 8, &|b| b[0] |= Attrs::HIDDEN)),
        ),
        (
            "a run without its owner column",
            delta.clone(),
            Box::new(move |x| drop_ids(x, 23..24)),
        ),
        (
            "a run with an accessed column",
            delta.clone(),
            Box::new(move |x| copy(x, 21, 22)),
        ),
        (
            "a run's created column of the wrong length",
            delta.clone(),
            Box::new(move |x| edit(x, 21, &|b| b.truncate(b.len() - 8))),
        ),
        (
            "a run's owner past the largest user ID",
            delta.clone(),
            Box::new(move |x| edit(x, 23, &|b| b[4] = 1)),
        ),
        (
            "a run row with a flag while flags are not kept",
            delta.clone(),
            Box::new(move |x| edit(x, 13, &|b| *b.last_mut().unwrap() |= Attrs::SYSTEM)),
        ),
        (
            "a manifest without its attributes",
            MANIFEST.to_string(),
            Box::new(move |x| drop_ids(x, 5..6)),
        ),
        (
            "a manifest naming no attribute",
            MANIFEST.to_string(),
            Box::new(move |x| edit(x, 5, &|b| b.fill(0))),
        ),
        (
            "a manifest naming an unknown attribute",
            MANIFEST.to_string(),
            Box::new(move |x| edit(x, 5, &|b| b[0] |= 0x20)),
        ),
        (
            "a manifest's attributes of two words",
            MANIFEST.to_string(),
            Box::new(move |x| edit(x, 5, &|b| b.extend_from_slice(&[0; 8]))),
        ),
        (
            "a manifest dropping the owner",
            MANIFEST.to_string(),
            Box::new(move |x| edit(x, 5, &|b| b[0] = AttrSet::CREATED.bits())),
        ),
        (
            "a manifest adding accessed",
            MANIFEST.to_string(),
            Box::new(move |x| edit(x, 5, &|b| b[0] |= AttrSet::ACCESSED.bits())),
        ),
    ];
    for (what, name, f) in cases {
        let m = model.clean_copy();
        resection(&m, &name, |x| f(x));
        refused(&m, what);
    }
    // The control: a flag where flags are kept opens, as does a manifest adding them (no
    // column of theirs to miss).
    let m = model.clean_copy();
    resection(&m, MANIFEST, |x| {
        edit(x, 5, &|b| b[0] |= AttrSet::FLAGS.bits())
    });
    let (_store, s) = opens(&m).unwrap();
    assert_eq!(s.attrs(), some.union(AttrSet::FLAGS));
    drop(_store);
    let (model, _) = saved_with(ALL);
    for name in [file_named(&model, "seg-"), file_named(&model, "delta-")] {
        let m = model.clean_copy();
        let flags = if name.starts_with("seg-") { 8 } else { 13 };
        resection(&m, &name, |x| edit(x, flags, &|b| b[0] |= Attrs::SYSTEM));
        assert!(opens(&m).is_ok(), "{name}");
    }

    // With nothing kept, any attribute section is unexpected, and the manifest has none.
    let (model, _) = saved_with(AttrSet::EMPTY);
    let seg = file_named(&model, "seg-");
    let delta = file_named(&model, "delta-");
    let cases: Vec<Case> = vec![
        (
            "a segment with a created column",
            seg.clone(),
            Box::new(move |x| {
                for k in 0..5 {
                    copy(x, 10 + k, 30 + k);
                }
            }),
        ),
        (
            "a segment with one part of an owner column",
            seg.clone(),
            Box::new(move |x| copy(x, 14, 54)),
        ),
        (
            "a segment row with a flag",
            seg.clone(),
            Box::new(move |x| edit(x, 8, &|b| b[0] |= Attrs::READONLY)),
        ),
        (
            "a run with an owner column",
            delta.clone(),
            Box::new(move |x| copy(x, 14, 23)),
        ),
        (
            "a run row with a flag",
            delta.clone(),
            Box::new(move |x| edit(x, 13, &|b| b[0] |= Attrs::HIDDEN)),
        ),
        (
            "a manifest naming created",
            MANIFEST.to_string(),
            Box::new(move |x| x.push((5, (AttrSet::CREATED.bits() as u64).to_le_bytes().to_vec()))),
        ),
        (
            // No attributes has one encoding: no section.
            "a manifest with an empty set of attributes",
            MANIFEST.to_string(),
            Box::new(move |x| x.push((5, 0u64.to_le_bytes().to_vec()))),
        ),
    ];
    for (what, name, f) in cases {
        let m = model.clean_copy();
        resection(&m, &name, |x| f(x));
        refused(&m, what);
    }
}
