//! What a person set aside to delete together: the list, what may be on it, and the check of
//! each entry just before it goes. What the disk says comes in as `Stamp`s, read by the caller.
//!
//! No byte is counted twice: a folder takes in what was set aside inside it, and an entry whose
//! folder is there already is not added again.

use oskit::path::{below, key};
use std::collections::{BTreeSet, HashMap};
use std::ops::Bound;
use std::path::{Component, Path, PathBuf};

/// More entries, or bytes, than this in one go are asked about once more.
pub const MANY: u64 = 10_000;
pub const LARGE: u64 = 20 << 30;

/// A folder whose size changed by more than a hundredth, or by this, is looked at again.
const DRIFT: u64 = 100 << 20;

/// An entry as the disk has it, read without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// The drive and the file on it: another file of the same name has another.
    pub id: (u64, u128),
    pub is_dir: bool,
    /// A link or a junction: what it leads to is not what would go.
    pub link: bool,
    /// Of a file; 0 for a folder.
    pub size: u64,
    /// When it was last written, in the units of the system.
    pub written: i128,
    /// How many names the file has.
    pub names: u64,
    /// Kept only by its cloud service: it takes no room here, and never reaches the bin.
    pub online: bool,
}

/// One entry set aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub path: PathBuf,
    /// All of it: a folder's files too.
    pub bytes: u64,
    pub files: u64,
    /// Those of `bytes` that were measured beside the index: the space files take, not how
    /// long they are. None once the folder was looked through.
    pub beside: u64,
    /// The bytes of a folder's files that are kept online only, once it was measured.
    pub online: u64,
    pub stamp: Stamp,
}

impl Held {
    /// What its going gives back, once the bin is emptied. A file with another name stays on
    /// the disk under that one, and one that is only online takes nothing.
    pub fn frees(&self) -> u64 {
        if !self.stamp.is_dir && (self.stamp.names > 1 || self.stamp.online) {
            return 0;
        }
        self.bytes - self.online.min(self.bytes)
    }
}

/// Why an entry is not what was set aside any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    Gone,
    /// Another file or folder has its name now, or it became a link.
    Other,
    /// Written to since.
    Written,
    /// A folder that holds much more or less than it did: it held this many bytes.
    Size(u64),
}

#[derive(Debug, Clone, Default)]
pub struct Aside {
    items: Vec<Held>,
    /// The `key` of each. Paths sort by their folders, so what lies in a folder comes right after
    /// it, and none of these lies in another: one look tells whether a path goes along with one,
    /// however many there are.
    keys: BTreeSet<PathBuf>,
}

impl Aside {
    pub fn items(&self) -> &[Held] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Put `new` on the list, but for what is there already, by itself or in a folder. A folder
    /// takes the place of what is on the list from inside it. Whether any was put there.
    pub fn add(&mut self, new: impl IntoIterator<Item = Held>) -> bool {
        let (before, mut taken) = (self.items.len(), false);
        for item in new {
            let at = key(&item.path);
            if self.over(&at).is_some() {
                continue;
            }
            let after = (Bound::Excluded(&*at), Bound::Unbounded);
            let inside = self.keys.range::<Path, _>(after);
            let inside: Vec<_> = inside.take_while(|k| k.starts_with(&at)).cloned().collect();
            for k in &inside {
                taken |= self.keys.remove(k);
            }
            self.keys.insert(at.into_owned());
            self.items.push(item);
        }
        let any = self.items.len() > before;
        if taken {
            self.drop_unkeyed();
        }
        any
    }

    /// Whether `path` goes with what is set aside: `Some(true)` as an entry of its own,
    /// `Some(false)` in a folder.
    pub fn holds(&self, path: &Path) -> Option<bool> {
        let at = key(path);
        Some(self.over(&at)? == at)
    }

    /// The key on the list that `key` is, or lies below.
    fn over(&self, key: &Path) -> Option<&Path> {
        let to = (Bound::Unbounded, Bound::Included(key));
        let last = self.keys.range::<Path, _>(to).next_back()?;
        key.starts_with(last).then_some(last)
    }

    /// Take these off the list. Whether any was there.
    pub fn remove<'a>(&mut self, paths: impl IntoIterator<Item = &'a PathBuf>) -> bool {
        let mut any = false;
        for p in paths {
            any |= self.keys.remove(&*key(p));
        }
        if any {
            self.drop_unkeyed();
        }
        any
    }

    /// Drop the items whose keys are gone.
    fn drop_unkeyed(&mut self) {
        let keys = &self.keys;
        self.items.retain(|h| keys.contains(&*key(&h.path)));
    }

    /// Know those of `now` that are on the list as they are now.
    pub fn renew<'a>(&mut self, now: impl IntoIterator<Item = &'a Held>) {
        let now: HashMap<&Path, &Held> = now.into_iter().map(|h| (&*h.path, h)).collect();
        for h in &mut self.items {
            if let Some(&now) = now.get(&*h.path) {
                h.clone_from(now);
            }
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.keys.clear();
    }

    pub fn bytes(&self) -> u64 {
        self.items.iter().map(|h| h.bytes).sum()
    }

    pub fn files(&self) -> u64 {
        self.items.iter().map(|h| h.files).sum()
    }

    pub fn frees(&self) -> u64 {
        self.items.iter().map(Held::frees).sum()
    }

    /// Whether it is so much that it is asked about once more.
    pub fn is_much(&self) -> bool {
        self.files().max(self.items.len() as u64) > MANY || self.bytes() > LARGE
    }
}

/// Whether `held` is still what was set aside: `now` is what the disk has at its path, and
/// `bytes` what a folder holds by now, where that is known.
pub fn check(held: &Held, now: Option<&Stamp>, bytes: Option<u64>) -> Result<(), Changed> {
    let (was, now) = (&held.stamp, now.ok_or(Changed::Gone)?);
    if was.id != now.id || was.is_dir != now.is_dir || was.link != now.link {
        return Err(Changed::Other);
    }
    if !was.is_dir {
        // Its count of names may change: the file is the same one.
        return match (was.size, was.written) == (now.size, now.written) {
            true => Ok(()),
            false => Err(Changed::Written),
        };
    }
    match bytes {
        Some(b) if drifted(held.bytes, b) => Err(Changed::Size(held.bytes)),
        _ => Ok(()),
    }
}

/// Whether a folder that held `was` bytes and now holds `now` is to be looked at again.
pub fn drifted(was: u64, now: u64) -> bool {
    let by = was.abs_diff(now);
    by > DRIFT || by > was / 100
}

/// How much of a place is never offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// The folder itself; what is in it may go.
    Itself,
    /// And everything in it.
    Below,
}

/// The places whose loss would break the system, an account or this program. Paths are to be
/// final ones, with no link in them (`Path::canonicalize`), here and in `offers`.
#[derive(Debug, Clone, Default)]
pub struct Kept {
    places: Vec<(PathBuf, Reach)>,
    /// What may go though a place kept holds it.
    but: Vec<(PathBuf, Reach)>,
}

impl Kept {
    pub fn new(places: Vec<(PathBuf, Reach)>) -> Kept {
        Kept {
            places,
            but: Vec::new(),
        }
    }

    /// Leave `whole` out of the places kept that hold them, with all that is in them, and of
    /// `emptied` only what is in them. A place kept inside one of them stays kept.
    pub fn but(mut self, whole: &[PathBuf], emptied: &[PathBuf]) -> Kept {
        let of = |v: &[PathBuf], reach| v.iter().map(move |p| (p.clone(), reach)).collect();
        let (whole, emptied): (Vec<_>, Vec<_>) =
            (of(whole, Reach::Below), of(emptied, Reach::Itself));
        self.but = [whole, emptied].concat();
        self
    }

    /// Whether `path`, which `place` holds, may go all the same.
    fn left_out(&self, path: &Path, place: &Path) -> bool {
        self.but.iter().any(|(p, reach)| {
            let itself = *reach == Reach::Itself && below(p, path);
            below(p, place) && below(path, p) && !itself
        })
    }

    /// Whether `path` may be set aside: not a drive, none of the places kept, nor a folder
    /// that one of them is in.
    pub fn offers(&self, path: &Path) -> bool {
        let named = path.components().any(|c| matches!(c, Component::Normal(_)));
        let up = path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
        // A share itself (`\\server\share`) has no name below its root either.
        path.is_absolute()
            && named
            && !up
            && self.places.iter().all(|(place, reach)| {
                let inside = *reach == Reach::Below && below(path, place);
                !below(place, path) && (!inside || self.left_out(path, place))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(p: &str) -> PathBuf {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut path = PathBuf::from(root);
        path.extend(p.split('/').filter(|s| !s.is_empty()));
        path
    }

    fn held(p: &str, bytes: u64, is_dir: bool) -> Held {
        Held {
            path: at(p),
            bytes,
            files: if is_dir { 10 } else { 1 },
            beside: 0,
            online: 0,
            stamp: Stamp {
                id: (1, u128::from(bytes)),
                is_dir,
                link: false,
                size: if is_dir { 0 } else { bytes },
                written: 5,
                names: 1,
                online: false,
            },
        }
    }

    #[test]
    fn no_byte_is_counted_twice() {
        let mut a = Aside::default();
        let file = |p, bytes| held(p, bytes, false);
        assert!(a.add([file("w/a/x", 10), file("w/a/y", 20), file("w/ab", 5)]));
        assert_eq!((a.bytes(), a.files()), (35, 3));
        // The folder takes in both, and not the one whose name only starts alike.
        assert!(a.add([held("w/a", 40, true)]));
        assert_eq!((a.bytes(), a.items().len()), (45, 2));
        assert!(!a.add([file("w/a/x", 10), file("w/ab", 5)]));
        assert_eq!(a.holds(&at("w/a/deep/z")), Some(false));
        assert_eq!(a.holds(&at("w/a")), Some(true));
        assert_eq!((a.holds(&at("w")), a.holds(&at("w/abc"))), (None, None));
        assert!(!a.remove(&[at("w/a/x")]));
        assert_eq!(a.bytes(), 45);
        assert!(a.remove(&[at("w/a")]));
        assert_eq!((a.bytes(), a.holds(&at("w/a/x"))), (5, None));
        // In one go too, whichever comes first.
        assert!(a.add([file("w/c/x", 1), held("w/c", 7, true), file("w/c/y", 1)]));
        assert_eq!((a.bytes(), a.items().len()), (12, 2));
    }

    #[test]
    fn what_was_measured_again_keeps_its_place() {
        let mut a = Aside::default();
        a.add([held("w/a", 40, true), held("w/b", 5, false)]);
        a.renew([&held("w/a", 60, true), &held("w/gone", 1, false)]);
        let bytes: Vec<u64> = a.items().iter().map(|h| h.bytes).collect();
        assert_eq!(bytes, [60, 5]);
    }

    /// The list does what one would that goes through all of it each time.
    #[test]
    fn it_holds_what_a_plain_list_would() {
        // Names that sort around the separator, and one that differs by case only.
        const NAMES: [&str; 6] = ["a", "a b", "a-b", "a.b", "ab", "A"];
        let mut n = 7u64;
        let mut next = |most: u64| {
            n = n
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (n >> 33) % most
        };
        let mut path = || {
            let names = (0..2 + next(3)).map(|_| NAMES[next(6) as usize]);
            names.collect::<Vec<_>>().join("/")
        };
        let mut a = Aside::default();
        let mut plain: Vec<Held> = Vec::new();
        let mut most = 0;
        for step in 0..3_000u64 {
            let new: Vec<Held> = (0..step % 4).map(|_| held(&path(), step, true)).collect();
            for h in &new {
                if !plain.iter().any(|p| below(&h.path, &p.path)) {
                    plain.retain(|p| !below(&p.path, &h.path));
                    plain.push(h.clone());
                }
            }
            a.add(new);
            if step % 3 == 0 {
                let gone = at(&path());
                plain.retain(|p| !(below(&p.path, &gone) && below(&gone, &p.path)));
                a.remove(&[gone]);
            }
            assert_eq!(a.items(), plain);
            let asked = at(&path());
            let over = plain.iter().find(|p| below(&asked, &p.path));
            assert_eq!(a.holds(&asked), over.map(|p| below(&p.path, &asked)));
            most = most.max(plain.len());
        }
        assert!(most > 9, "{most}");
    }

    #[test]
    fn a_cache_may_go_though_a_place_kept_holds_it() {
        let kept = Kept::new(vec![
            (at("u/data"), Reach::Below),
            (at("u/data/temp/index"), Reach::Below),
        ]);
        let kept = kept.but(&[at("u/data/npm")], &[at("u/data/temp")]);
        for p in ["u/data/npm", "u/data/npm/x", "u/data/temp/old"] {
            assert!(kept.offers(&at(p)), "{p}");
        }
        let not = [
            "u/data",
            "u/data/npmx",
            "u/data/temp",
            "u/data/temp/index",
            "u/data/temp/index/names",
        ];
        for p in not {
            assert!(!kept.offers(&at(p)), "{p}");
        }
    }

    #[test]
    fn what_takes_no_room_frees_none() {
        let mut a = Aside::default();
        let (mut twice, mut online) = (held("w/twice", 10, false), held("w/online", 20, false));
        twice.stamp.names = 2;
        online.stamp.online = true;
        let mut part = held("w/part", 40, true);
        part.online = 15;
        a.add([twice, online, held("w/plain", 30, false), part]);
        assert_eq!((a.bytes(), a.frees()), (100, 55));
    }

    #[test]
    fn many_entries_or_bytes_are_asked_about_again() {
        let mut a = Aside::default();
        a.add([held("w/a", LARGE, false)]);
        assert!(!a.is_much());
        a.add([held("w/b", 1, false)]);
        assert!(a.is_much());
        a.clear();
        let mut many = held("w/c", 1, true);
        many.files = MANY + 1;
        a.add([many]);
        assert!(a.is_much());
    }

    #[test]
    fn an_entry_that_is_not_what_it_was_is_told_apart() {
        let file = held("w/f", 100, false);
        let ok = file.stamp;
        assert_eq!(check(&file, Some(&ok), None), Ok(()));
        assert_eq!(check(&file, None, None), Err(Changed::Gone));
        let with = |f: fn(&mut Stamp)| {
            let mut s = ok;
            f(&mut s);
            check(&file, Some(&s), None)
        };
        assert_eq!(with(|s| s.id.1 += 1), Err(Changed::Other));
        assert_eq!(with(|s| s.is_dir = true), Err(Changed::Other));
        assert_eq!(with(|s| s.link = true), Err(Changed::Other));
        assert_eq!(with(|s| s.size += 1), Err(Changed::Written));
        assert_eq!(with(|s| s.written += 1), Err(Changed::Written));
        assert_eq!(with(|s| s.names += 1), Ok(()));

        let folder = held("w/d", 50 << 30, true);
        let now = |bytes| check(&folder, Some(&folder.stamp), Some(bytes));
        assert_eq!(check(&folder, Some(&folder.stamp), None), Ok(()));
        assert_eq!(now((50 << 30) + DRIFT), Ok(()));
        assert_eq!(now((50 << 30) + DRIFT + 1), Err(Changed::Size(50 << 30)));
        let small = held("w/s", 1000, true);
        let now = |bytes| check(&small, Some(&small.stamp), Some(bytes));
        assert_eq!(now(990), Ok(()));
        assert_eq!(now(989), Err(Changed::Size(1000)));
        // Written in since, a folder is the same one: its time does not count.
        let mut later = small.stamp;
        later.written += 1;
        assert_eq!(check(&small, Some(&later), Some(1000)), Ok(()));
    }

    #[test]
    fn places_that_must_stay_are_not_offered_nor_folders_they_are_in() {
        let kept = Kept::new(vec![
            (at("Windows"), Reach::Below),
            (at("Users/dana"), Reach::Itself),
            (at("Users/dana/AppData"), Reach::Below),
        ]);
        for no in [
            "",
            "Windows",
            "Windows/Temp/x",
            "Users",
            "Users/dana",
            "Users/dana/AppData",
            "Users/dana/AppData/Local/x",
        ] {
            assert!(!kept.offers(&at(no)), "{no}");
        }
        for yes in [
            "Users/dana/Videos",
            "Users/dana/a.txt",
            "Windows.old",
            "Work/Windows",
        ] {
            assert!(kept.offers(&at(yes)), "{yes}");
        }
        assert!(!kept.offers(Path::new("Videos")));
        assert!(!kept.offers(&at("Users/dana/Videos").join("..")));
        if cfg!(windows) {
            assert!(!kept.offers(&at("WINDOWS/temp")));
        }
    }
}
