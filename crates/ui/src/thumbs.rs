//! Small pictures of photos for the result rows, as a phone's file and photo apps show them.
//!
//! A window says which photos are on its screen ([`Photos::show`]), all of them each time, so a
//! row that scrolled away or went with its query is not read any more. They are made in the
//! background, `AT_ONCE` at a time and the topmost first, by the code that makes the preview's
//! (`pictures::picture_unless`), which stops where no window shows the photo now. One that never
//! comes back holds up the others for a moment, not for good (`preview::turns`). A row takes
//! its picture with [`get`], which never waits: it shows its type's icon until the picture is
//! made. Each one made wakes the windows that wait for one to draw again (`fileicons::arrivals`).
//!
//! `DIZZY_THUMBS=0` turns them off.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use iced::widget::image;
use tokio::sync::Notify;

use crate::pictures::For;
use crate::preview::turns::Turns;

/// Pixels on the short side of a photo as it is read, which is all of it that a row shows, as a
/// square: on a desktop the highest row's 60 px at 2x.
const SIDE: u32 = 120;
/// Pictures kept, some screens of them; the oldest go first. Each takes 57 KiB, so at most 9 MiB,
/// and none once no window has rows for them.
const KEEP: usize = 160;
/// The same on a touch screen, whose pictures are larger: a row's 56 dp at 3x, and a large row's
/// 80 dp (`Table::large`) at a little over 2x. As much memory, for fewer.
const TOUCH_SIDE: u32 = 180;
const TOUCH_KEEP: usize = 70;
/// Photos read at a time. A screen of them, 20 of 12 MP that have to be decoded, takes 1.2 s one
/// by one; two leave most machines a core or more for the window and a search.
const AT_ONCE: usize = 2;
/// How long one keeps others waiting, and the most threads that hang (a disk that does not
/// answer, a thumbnailer of the system's that never ends) before no more photos are read.
const OVERDUE: Duration = Duration::from_secs(1);
const THREADS: usize = 8;

/// A picture for this file: by path, modified time and size, so a changed photo is made again, and
/// one that took the name of another of the same second, as photos taken in a burst are.
pub type Key = (PathBuf, i64, u64);

#[derive(Default)]
struct State {
    /// The photos each window shows, from the top. The window that changed last is the last.
    windows: Vec<(u64, Vec<Key>)>,
    /// None for one that cannot be made (a format only the system reads, a damaged file) or is
    /// not to be read (`here`): the icon stays.
    made: HashMap<Key, Option<image::Handle>>,
    /// The keys of `made`, oldest first, for `KEEP`.
    order: VecDeque<Key>,
    /// The photos being made now.
    making: Vec<Key>,
    worker: bool,
}

impl State {
    fn shows(&self, key: &Key) -> bool {
        self.windows.iter().any(|(_, keys)| keys.contains(key))
    }

    /// The photo to make next, which is then being made.
    fn next(&mut self) -> Option<Key> {
        let mut shown = self.windows.iter().rev().flat_map(|(_, keys)| keys);
        let key = shown.find(|key| !self.made.contains_key(key) && !self.making.contains(key));
        self.making.extend(key.cloned());
        key.cloned()
    }

    /// It is not being made any more.
    fn ended(&mut self, key: &Key) {
        self.making.retain(|making| making != key);
    }

    /// `window` shows `photos` now, or has no rows for them.
    fn show(&mut self, window: u64, photos: Option<Vec<Key>>) {
        self.windows.retain(|(w, _)| *w != window);
        self.windows.extend(photos.map(|keys| (window, keys)));
        if self.windows.is_empty() {
            (self.made, self.order) = Default::default();
        }
    }

    fn keep(&mut self, key: Key, made: Option<image::Handle>) {
        self.ended(&key);
        // One that scrolled away as it was made was paid for, so it is kept, but not once no
        // window has rows for it.
        if self.windows.is_empty() {
            return;
        }
        self.made.insert(key.clone(), made);
        self.order.push_back(key);
        let most = if crate::system::touch() {
            TOUCH_KEEP
        } else {
            KEEP
        };
        if self.order.len() > most {
            let old = self.order.iter().position(|key| !self.shows(key));
            if let Some(old) = old.and_then(|i| self.order.remove(i)) {
                self.made.remove(&old);
            }
        }
    }
}

#[derive(Default)]
struct Cache {
    state: Mutex<State>,
    /// There may be a photo to make.
    work: Notify,
}

fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(Cache::default)
}

fn state() -> MutexGuard<'static, State> {
    cache().state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether rows show pictures of photos at all: not under tests (rows look the same on every
/// machine) but for those that ask, nor with `DIZZY_THUMBS=0`.
fn enabled() -> bool {
    #[cfg(test)]
    return TEST_ON.with(Cell::get);
    #[cfg(not(test))]
    {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("DIZZY_THUMBS").is_none_or(|v| v != "0"))
    }
}

#[cfg(test)]
thread_local! {
    static TEST_ON: Cell<bool> = const { Cell::new(false) };
}

/// Show pictures for the rest of this test's thread.
#[cfg(test)]
pub fn on_for_test() {
    TEST_ON.with(|t| t.set(true));
}

/// Whether a row for this file gets a picture: a photo or an image we decode.
pub fn wanted(path: &Path, is_dir: bool) -> bool {
    enabled() && !is_dir && crate::pictures::kind(path) == crate::pictures::Kind::Image
}

/// What the picture of a row's file goes by.
pub fn key(row: &engine::Row) -> Key {
    (row.path.clone(), row.modified, row.size)
}

/// The picture of a row's file, if it is made; if not, the view being built waits for it.
pub fn get(row: &engine::Row) -> Option<image::Handle> {
    let made = state().made.get(&key(row)).cloned();
    if made.is_none() {
        crate::fileicons::wait();
    }
    made.flatten()
}

/// The photos one window shows.
pub struct Photos {
    window: u64,
    /// None while the window has no rows for them.
    shown: Option<Vec<Key>>,
}

impl Default for Photos {
    fn default() -> Photos {
        static WINDOWS: AtomicU64 = AtomicU64::new(0);
        Photos {
            window: WINDOWS.fetch_add(1, Ordering::Relaxed),
            shown: None,
        }
    }
}

impl Photos {
    /// These photos are on the window's screen now, and no others. They are made in the
    /// background.
    pub fn show(&mut self, photos: Vec<Key>) {
        // Not a window with nothing to show yet: the hidden summon window has nothing to keep.
        let was = self.shown.as_ref();
        if was.map_or(photos.is_empty(), |was| *was == photos) {
            return;
        }
        self.shown = Some(photos.clone());
        let mut s = state();
        s.show(self.window, Some(photos));
        if !s.worker {
            s.worker = true;
            let _ = std::thread::Builder::new()
                .name("dizzy-pictures".into())
                .spawn(work);
        }
        drop(s);
        cache().work.notify_one();
    }

    /// The window has no rows for pictures: what they took goes back to the system, unless
    /// another window has some.
    pub fn let_go(&mut self) {
        if self.shown.take().is_some() {
            state().show(self.window, None);
            engine::ask_for_trim();
        }
    }

    #[cfg(test)]
    pub fn shown(&self) -> Vec<&Path> {
        let shown = self.shown.iter().flatten();
        shown.map(|(path, ..)| path.as_path()).collect()
    }
}

impl Drop for Photos {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// Give each photo a thread as its turn comes, for as long as the app runs.
fn work() {
    static TURNS: Turns = Turns::new(AT_ONCE, THREADS, OVERDUE);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build();
    let Ok(runtime) = runtime else {
        return;
    };
    runtime.block_on(async {
        while let Some(turn) = TURNS.next().await {
            let key = loop {
                let next = state().next();
                match next {
                    Some(key) => break key,
                    None => cache().work.notified().await,
                }
            };
            tokio::spawn(turn.read(move || {
                read(key);
                Some(())
            }));
        }
    });
}

/// Make the picture of one photo, unless no window shows it by then.
fn read(key: Key) {
    let gone = Cell::new(false);
    let stopped = || {
        gone.set(gone.get() || !state().shows(&key));
        gone.get()
    };
    let read = || make(&key.0, &stopped);
    let made = catch_unwind(AssertUnwindSafe(read)).ok().flatten();
    // A picture that could not be made shows as it did before: nothing to draw.
    let shows = made.is_some();
    if shows || !gone.get() {
        state().keep(key, made);
    } else {
        // Read again if it shows again, which it may by now.
        state().ended(&key);
        cache().work.notify_one();
    }
    if shows {
        crate::fileicons::wake();
    }
}

fn make(path: &Path, stopped: &dyn Fn() -> bool) -> Option<image::Handle> {
    if !here(path, engine::may_fetch) {
        return None;
    }
    let side = if crate::system::touch() {
        TOUCH_SIDE
    } else {
        SIDE
    };
    let p = crate::pictures::picture_unless(path, For::Row(side), stopped)?;
    let (side, rgba) = square(p.width as usize, p.height as usize, &p.rgba);
    (side > 0).then(|| image::Handle::from_rgba(side as u32, side as u32, rgba))
}

/// The middle of a picture, a square as wide as its short side, and its corners rounded
/// (`tk::RADIUS_SM` in a row of 56 px). Cut here once, as the software renderer draws a picture
/// that covers its place over what is beside it, and does not round one.
fn square(width: usize, height: usize, rgba: &[u8]) -> (usize, Vec<u8>) {
    let side = width.min(height);
    let (left, top) = ((width - side) / 2, (height - side) / 2);
    let lines = rgba.chunks_exact(width.max(1) * 4).skip(top).take(side);
    let mut cut: Vec<u8> = lines
        .flat_map(|line| &line[left * 4..][..side * 4])
        .copied()
        .collect();
    let radius = side / 11;
    for y in 0..radius {
        for x in 0..radius {
            let out = |at: usize| (radius - at) as f32 - 0.5;
            let within = (radius as f32 + 0.5 - out(x).hypot(out(y))).clamp(0.0, 1.0);
            let (right, bottom) = (side - 1 - x, side - 1 - y);
            for (x, y) in [(x, y), (right, y), (x, bottom), (right, bottom)] {
                let alpha = &mut cut[(y * side + x) * 4 + 3];
                *alpha = (f32::from(*alpha) * within) as u8;
            }
        }
    }
    (side, cut)
}

/// Whether `path` can be read from this machine's own disks: a row on screen is no reason to
/// fetch a file from a network share, or one that only its cloud service has. Nor is a link
/// followed, which may lead to either.
fn here(path: &Path, may_fetch: impl Fn(&Path) -> bool) -> bool {
    let own = |m: std::fs::Metadata| m.is_file() && !crate::recycle::online(&m);
    !may_fetch(path) && std::fs::symlink_metadata(path).is_ok_and(own)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        (PathBuf::from(name), 7, 1000)
    }

    fn picture() -> Option<image::Handle> {
        Some(image::Handle::from_rgba(1, 1, vec![0; 4]))
    }

    /// Make all that is asked for, in turn.
    fn make_all(s: &mut State) -> Vec<String> {
        let mut read = Vec::new();
        while let Some(key) = s.next() {
            read.push(key.0.display().to_string());
            s.keep(key, picture());
        }
        read
    }

    #[test]
    fn only_what_shows_now_is_read_from_the_top() {
        let mut s = State::default();
        assert!(s.next().is_none());
        s.show(1, Some(vec![key("a"), key("b"), key("c")]));
        assert_eq!(s.next(), Some(key("a")));
        s.keep(key("a"), picture());
        // Scrolled: b went before its turn, and is not read.
        s.show(1, Some(vec![key("c"), key("d")]));
        assert_eq!(make_all(&mut s), ["c", "d"]);
        // Back at the top, only b is left to read.
        s.show(1, Some(vec![key("a"), key("b"), key("c")]));
        assert_eq!(make_all(&mut s), ["b"]);
        // A photo that changed is another picture.
        s.show(1, Some(vec![(PathBuf::from("a"), 8, 1000)]));
        assert_eq!(make_all(&mut s), ["a"]);
        // So is another of the same second that took its name.
        s.show(1, Some(vec![(PathBuf::from("a"), 8, 1001)]));
        assert_eq!(make_all(&mut s), ["a"]);
    }

    /// One that never comes back leaves the others to the next turns, and is not begun again.
    #[test]
    fn a_photo_being_made_is_not_begun_again() {
        let mut s = State::default();
        let all = || Some(vec![key("hangs"), key("a"), key("b")]);
        s.show(1, all());
        assert_eq!(s.next(), Some(key("hangs")));
        assert_eq!(make_all(&mut s), ["a", "b"]);
        s.show(1, None);
        s.show(1, all());
        assert_eq!(make_all(&mut s), ["a", "b"]);
        // It scrolled away before it was read.
        s.ended(&key("hangs"));
        assert_eq!(make_all(&mut s), ["hangs"]);
    }

    #[test]
    fn a_photo_that_cannot_be_made_is_tried_once() {
        let mut s = State::default();
        s.show(1, Some(vec![key("broken"), key("b")]));
        s.keep(key("broken"), None);
        assert_eq!(make_all(&mut s), ["b"]);
        s.show(1, Some(Vec::new()));
        s.show(1, Some(vec![key("broken"), key("b")]));
        assert_eq!(s.next(), None);
    }

    #[test]
    fn two_windows_share_the_pictures_which_go_with_the_last_of_them() {
        let mut s = State::default();
        s.show(1, Some(vec![key("a"), key("b")]));
        s.show(2, Some(vec![key("b"), key("c")]));
        // The window that changed last comes first.
        assert_eq!(make_all(&mut s), ["b", "c", "a"]);
        s.show(2, None);
        assert_eq!(s.made.len(), 3);
        s.show(1, Some(Vec::new()));
        assert_eq!(s.made.len(), 3, "scrolled to rows with no photo");
        s.show(1, None);
        assert_eq!((s.made.len(), s.order.len()), (0, 0));
        // The one under way as they went is not kept for nobody.
        s.keep(key("d"), picture());
        assert_eq!((s.made.len(), s.order.len()), (0, 0));
    }

    #[test]
    fn the_oldest_pictures_go_but_never_one_that_shows() {
        let mut s = State::default();
        let first = |n: usize| (0..n).map(|i| key(&format!("{i}"))).collect::<Vec<_>>();
        s.show(1, Some(first(2)));
        make_all(&mut s);
        for i in 2..KEEP + 5 {
            s.show(1, Some(vec![key("0"), key(&format!("{i}"))]));
            assert_eq!(make_all(&mut s), [format!("{i}")]);
        }
        assert_eq!((s.made.len(), s.order.len()), (KEEP, KEEP));
        assert!(s.made.contains_key(&key("0")), "it still shows");
        assert!(!s.made.contains_key(&key("1")));
    }

    /// The middle of a wide photo and of a high one, with the corners gone and the edges whole.
    #[test]
    fn a_picture_is_cut_to_a_square_with_round_corners() {
        for (w, h) in [(160, 90), (90, 160), (90, 90)] {
            let (left, top) = ((w - 90) / 2, (h - 90) / 2);
            let pixel = |i: usize| [(i % w) as u8, (i / w) as u8, 9, 255];
            let rgba: Vec<u8> = (0..w * h).flat_map(pixel).collect();
            let (side, cut) = square(w, h, &rgba);
            assert_eq!((side, cut.len()), (90, 90 * 90 * 4));
            let at = |x: usize, y: usize| &cut[(y * 90 + x) * 4..][..4];
            for (x, y) in [(45, 45), (45, 0), (0, 45), (89, 45), (45, 89), (9, 9)] {
                let from = [(left + x) as u8, (top + y) as u8, 9, 255];
                assert_eq!(at(x, y), from, "{w} by {h}, at {x}, {y}");
            }
            for (x, y) in [(0, 0), (89, 0), (0, 89), (89, 89)] {
                assert_eq!(at(x, y)[3], 0, "{w} by {h}, at {x}, {y}");
            }
        }
        for (w, h) in [(0, 0), (0, 5), (1, 1), (1, 160), (3, 2)] {
            let (side, cut) = square(w, h, &vec![200; w * h * 4]);
            assert_eq!((side, cut.len()), (w.min(h), w.min(h).pow(2) * 4));
        }
    }

    #[test]
    fn a_wide_photo_is_as_sharp_as_any() {
        let dir = testkit::TempDir::new();
        for (w, h, side) in [
            (400, 300, 120),
            (1200, 300, 120),
            (300, 900, 120),
            (300, 300, 120),
            // Not made larger than it is, and of a panorama less.
            (400, 90, 90),
            (2400, 200, 40),
        ] {
            let path = dir.path().join(format!("{w} {h}.png"));
            ::image::RgbImage::new(w, h).save(&path).unwrap();
            let Some(image::Handle::Rgba { width, height, .. }) = make(&path, &|| false) else {
                panic!("no picture of {w} by {h}");
            };
            assert_eq!((width, height), (side, side), "{w} by {h}");
        }
    }

    #[test]
    fn a_share_and_a_link_are_not_read() {
        let dir = testkit::TempDir::new();
        let photo = dir.path().join("photo.png");
        std::fs::write(&photo, "a photo").unwrap();
        assert!(here(&photo, |_| false));
        assert!(!here(&photo, |p| p == photo), "on a share");
        assert!(!here(&dir.path().join("gone.png"), |_| false));
        assert!(!here(dir.path(), |_| false));
        #[cfg(unix)]
        {
            let link = dir.path().join("link.png");
            std::os::unix::fs::symlink(&photo, &link).unwrap();
            assert!(!here(&link, |_| false));
        }
    }
}
