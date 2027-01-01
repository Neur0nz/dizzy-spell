//! Search inside files (`content:`): the reader the engine asks for files' text
//! (`engine::TextSource`). Documents are read in helper processes, this executable started
//! again with `content::worker::ARG` (`serve_if_asked`, first in `main`), so that a file that
//! hangs or crashes a decoder costs a helper, not the window. Texts read are kept for the
//! session, encrypted under a key in memory (`content::session::Session`).
//!
//! Files on network shares are read more gently: the engine asks sooner, `content::pool` reads as
//! many at once as the server answers quickly, each gets time for its bytes, and a timeout there
//! is not held against the file.
//!
//! The words of files in folders the person chose are kept on disk (`content::index`), so that a
//! search reads only the files it shows. `keeper` keeps them up to date.
//!
//! Their scanned pages are read too, once the person turns that on, by helpers of another kind
//! (`dizzy_ocr`), with `models` downloaded for the languages chosen.
//!
//! On Android an app cannot start itself as a helper, so there is no reader and the engine
//! refuses `content:`.

pub use appcore::inside::*;

#[cfg(not(target_os = "android"))]
mod keeper;
#[cfg(not(target_os = "android"))]
mod models;

/// Serve as a helper and exit, if this process was started as one. First in `main`.
pub fn serve_if_asked() {
    #[cfg(not(target_os = "android"))]
    {
        content::worker::serve_if_asked();
        dizzy_ocr::serve_if_asked();
    }
}

/// The reader of this run, for `broke`.
#[cfg(not(target_os = "android"))]
static READER: std::sync::OnceLock<std::sync::Arc<Reader>> = std::sync::OnceLock::new();

/// What keeps the chosen folders' words, or why the list of them cannot be read: it is not
/// written over then. None in a run that saves nothing.
#[cfg(not(target_os = "android"))]
static KEEPER: std::sync::OnceLock<std::io::Result<keeper::Keeper>> = std::sync::OnceLock::new();

/// The index of words has others now, or lacks some (`written`).
#[cfg(not(target_os = "android"))]
static WRITTEN: crate::signal::Signal<()> = crate::signal::Signal::new();

/// What the window asks of the keeper, which does nothing where there is none.
#[cfg(not(target_os = "android"))]
mod asks {
    use super::*;
    use std::path::PathBuf;

    fn keeper() -> Option<&'static keeper::Keeper> {
        KEEPER.get()?.as_ref().ok()
    }

    /// Each time the index has words that a search did not find before, or lacks some.
    pub fn written() -> impl iced::futures::Stream<Item = ()> {
        WRITTEN.newest(std::time::Duration::from_millis(100))
    }

    /// The program ends: have the words of the files just read written, which stopping waits for
    /// a moment (`wait_for_running`). Without that they are read again.
    pub fn finish() {
        let Some(keeper) = keeper() else {
            return;
        };
        let running = crate::Running::start();
        oskit::spawn("inside-end", move || {
            let _running = running;
            keeper.finish();
        });
    }

    /// The folders chosen; `None` in a run that keeps no words.
    pub fn chosen() -> Option<Chosen> {
        keeper().map(|k| k.chosen())
    }

    /// Why this run keeps no words.
    pub fn why_none() -> String {
        match KEEPER.get() {
            Some(Err(e)) => {
                format!("The list of folders cannot be read, and is left as it is: {e}.")
            }
            _ => "This run keeps nothing on disk, so there is nothing to choose.".into(),
        }
    }

    pub fn choose(chosen: Chosen) {
        keeper().inspect(|k| k.choose(chosen));
    }

    /// Fetch the models that could not be fetched.
    pub fn fetch_again() {
        keeper().inspect(|k| k.fetch_again());
    }

    /// The languages to read scanned pages in at first.
    pub fn first_languages() -> Vec<&'static Language> {
        let keyboards = crate::layouts::known().unwrap_or_default();
        let keyboards: Vec<_> = keyboards.into_iter().map(|l| (l.name, l.short)).collect();
        Scans::start_with(&keyboards)
    }

    pub fn clear(chosen: Chosen) {
        keeper().inspect(|k| k.clear(chosen));
    }

    pub fn count(folders: Vec<PathBuf>) {
        keeper().inspect(|k| k.count(folders));
    }

    pub fn names_changed() {
        keeper().inspect(|k| k.names_changed());
    }

    pub fn report() -> Report {
        keeper().map_or_else(Report::default, |k| k.report())
    }

    /// Whether files with this extension can be read.
    pub fn readable(ext: &str) -> bool {
        content::Kind::of_ext(ext).is_some()
    }

    pub fn on_share(path: &std::path::Path) -> bool {
        READER.get().is_some_and(|r| r.server_of(path).is_some())
    }

    /// Folders to offer: the person's own, and the shares and folders on them that are searched
    /// by name. Asks the disk (`real`).
    pub fn offered(engine: &engine::Engine) -> Vec<PathBuf> {
        let mut folders = crate::shown::own_folders();
        folders.retain(|f| searched(engine, f));
        let mut folders: Vec<PathBuf> = folders.into_iter().map(real).collect();
        let places = engine.settings().places.into_iter();
        let places = places.filter(|p| p.index).map(|p| real(p.path));
        let shares: Vec<PathBuf> = places.filter(|p| on_share(p)).collect();
        for p in &shares {
            let inner = |q: &PathBuf| p != q && p.starts_with(q);
            if !shares.iter().any(inner) && !folders.contains(p) {
                folders.push(p.clone());
            }
        }
        folders
    }

    /// A folder as the index of names has it: links and drive letters of shares resolved. Asks
    /// the disk.
    pub fn real(folder: PathBuf) -> PathBuf {
        let real = engine::real_roots(std::slice::from_ref(&folder)).pop();
        real.unwrap_or(folder)
    }
}

#[cfg(target_os = "android")]
mod asks {
    use super::*;
    use std::path::PathBuf;

    pub fn written() -> impl iced::futures::Stream<Item = ()> {
        iced::futures::stream::pending()
    }
    pub fn finish() {}
    pub fn chosen() -> Option<Chosen> {
        None
    }
    pub fn choose(_: Chosen) {}
    pub fn fetch_again() {}
    pub fn first_languages() -> Vec<&'static Language> {
        Vec::new()
    }
    pub fn clear(_: Chosen) {}
    pub fn count(_: Vec<PathBuf>) {}
    pub fn names_changed() {}
    pub fn report() -> Report {
        Report::default()
    }
    pub fn why_none() -> String {
        String::new()
    }
    pub fn real(folder: PathBuf) -> PathBuf {
        folder
    }
    pub fn readable(_: &str) -> bool {
        false
    }
    pub fn on_share(_: &std::path::Path) -> bool {
        false
    }
    pub fn offered(_: &engine::Engine) -> Vec<PathBuf> {
        Vec::new()
    }
}

pub use asks::*;

/// Whether the files of `folder` are searched by name: it is in a folder that is, and neither
/// it nor the nearest place above it is left out. The places may be written through a link, such
/// as a home folder that is one: where they do not fit as written, this asks the disk.
#[cfg(not(target_os = "android"))]
fn searched(engine: &engine::Engine, folder: &std::path::Path) -> bool {
    let mut places: Vec<_> = engine.settings().places;
    let mut roots = engine.roots();
    let fits = |places: &[engine::Place], roots: &[std::path::PathBuf]| {
        let nearest = folder
            .ancestors()
            .find_map(|a| places.iter().rev().find(|p| p.path == a));
        nearest.is_none_or(|p| p.index) && roots.iter().any(|r| folder.starts_with(r))
    };
    if fits(&places, &roots) {
        return true;
    }
    for p in &mut places {
        p.path = real(std::mem::take(&mut p.path));
    }
    roots = engine::real_roots(&roots);
    fits(&places, &roots)
}

/// Whether reading the text of `path`, as it is now, hung or crashed a helper: this window's
/// own decoders then leave it alone.
pub fn broke(path: &std::path::Path) -> bool {
    #[cfg(not(target_os = "android"))]
    return READER.get().is_some_and(|r| r.session.broke(path));
    #[cfg(target_os = "android")]
    {
        let _ = path;
        false
    }
}

/// Give `engine` the reader for `content:` searches.
#[cfg(not(target_os = "android"))]
pub fn install(engine: &engine::Engine) {
    use content::pool::{Config, Pool};
    use content::session::Session;
    use content::skip::SkipList;
    use std::sync::Arc;

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    // Files that hung or crashed a helper are remembered beside the index, until they change;
    // with `DIZZY_NO_SAVE`, which keeps nothing there, for this run only.
    let dir = engine::default_index_dir()
        .filter(|d| d.is_dir() && std::env::var_os("DIZZY_NO_SAVE").is_none());
    let skips = dir.as_ref().map_or_else(SkipList::in_memory, |d| {
        SkipList::open(&d.join("content-skips"))
    });
    // This run's texts stay on this computer: a portable copy may be on a share or a stick.
    let store = dir
        .filter(|_| oskit::dirs::portable().is_none())
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("content-texts-{}", std::process::id()));
    let session = Session::new(Pool::new(Config::new(exe)), skips, Some(&store));
    let reader = Arc::new(Reader::new(session.learning_behind()));
    let _ = READER.set(reader.clone());
    engine.set_text_source(Some(reader.clone()), engine::ContentGuard::default());
    // Not in tests, which share the settings folder of whoever runs them. The index's own
    // folder may not be there: a first run is only making it, and it goes once the index of names
    // is kept elsewhere.
    let save = !cfg!(test) && std::env::var_os("DIZZY_NO_SAVE").is_none();
    let dir = engine::default_index_dir().filter(|_| save);
    if let (Some(dir), Some(settings)) = (dir, appcore::store::default_dir()) {
        let keeper = appcore::store::load_inside(&settings).map(|chosen| {
            let models = models::Models::new(dir.join("ocr-models"), models::download);
            let skips = dir.join("scan-skips");
            let (dir, saver) = (dir.join("content-words"), crate::system::battery_saver);
            let scans = keeper::Scanning::new(models, skips);
            keeper::Keeper::start(engine.downgrade(), reader, dir, chosen, saver, scans)
        });
        let _ = KEEPER.set(keeper);
    }
}

#[cfg(target_os = "android")]
pub fn install(_: &engine::Engine) {}

#[cfg(not(target_os = "android"))]
struct Reader {
    session: content::session::Session,
    /// The network mounts, and when they were read: again after `SHARES_FOR`, as shares come
    /// and go (Linux reads its mount table; Windows tells a share by its UNC path).
    shares: std::sync::Mutex<Option<(std::time::Instant, engine::Shares)>>,
    /// The words kept, once the keeper has opened them.
    index: std::sync::OnceLock<content::index::Index>,
    /// How many files searches read now, and when one last did.
    searching: std::sync::Mutex<(usize, Option<std::time::Instant>)>,
    /// How many files `learn` read.
    #[cfg(test)]
    learned: std::sync::atomic::AtomicUsize,
}

#[cfg(not(target_os = "android"))]
const SHARES_FOR: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(not(target_os = "android"))]
impl Reader {
    fn new(session: content::session::Session) -> Reader {
        Reader {
            session,
            shares: Default::default(),
            index: Default::default(),
            searching: Default::default(),
            #[cfg(test)]
            learned: Default::default(),
        }
    }

    /// The words kept in `dir`, opened the first time. For the keeper's thread alone.
    fn index(&self, dir: &std::path::Path) -> std::io::Result<&content::index::Index> {
        if self.index.get().is_none() {
            let _ = self.index.set(content::index::Index::open(dir)?);
        }
        Ok(self.index.get().expect("just set"))
    }

    /// Whether a search reads files now, or did a moment ago.
    fn searching(&self) -> bool {
        let (now, last) = *self.searching.lock().unwrap();
        now > 0 || last.is_some_and(|l| l.elapsed() < std::time::Duration::from_millis(300))
    }

    /// The server a file is read from, if it is on a share.
    fn server_of(&self, path: &std::path::Path) -> Option<String> {
        self.shares(|s| s.holds(path).then(|| s.server_of(path)))
    }

    /// Whether a file is on a share that did not answer.
    fn is_down(&self, path: &std::path::Path) -> bool {
        let server = self.server_of(path);
        server.is_some_and(|s| self.session.is_down(&s))
    }

    /// Have `index` keep a file's words (`Session::learn`).
    fn learn(
        &self,
        index: &content::index::Index,
        path: &std::path::Path,
        size: u64,
        modified: i64,
        words: &mut content::index::Words,
        stop: &dyn Fn() -> bool,
    ) -> std::io::Result<content::session::Learned> {
        #[cfg(test)]
        {
            assert!(!path.ends_with("panics.txt"), "in a test");
            self.learned
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.asked(path, size, modified, |file| {
            self.session.learn(index, file, words, stop)
        })
    }

    fn asked<T>(
        &self,
        path: &std::path::Path,
        size: u64,
        modified: i64,
        ask: impl FnOnce(content::session::Asked<'_>) -> T,
    ) -> T {
        let server = self.server_of(path);
        ask(content::session::Asked {
            path,
            size,
            modified,
            server: server.as_deref(),
        })
    }

    fn shares<T>(&self, ask: impl FnOnce(&engine::Shares) -> T) -> T {
        let mut g = self.shares.lock().unwrap();
        let now = std::time::Instant::now();
        let (_, shares) = match g.take_if(|(at, _)| now.duration_since(*at) <= SHARES_FOR) {
            Some(recent) => g.insert(recent),
            None => g.insert((now, engine::Shares::now())),
        };
        ask(shares)
    }
}

#[cfg(not(target_os = "android"))]
impl engine::TextSource for Reader {
    fn extensions(&self) -> &[&[u8]] {
        content::extensions()
    }

    fn on_share(&self, path: &std::path::Path) -> bool {
        self.shares(|s| s.holds(path))
    }

    fn text(
        &self,
        path: &std::path::Path,
        size: u64,
        modified: i64,
        stop: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), engine::Unread> {
        use content::pool::Unread;
        let _reading = Reading::start(self);
        self.asked(path, size, modified, |f| self.session.read(f, stop, take))
            .map_err(|why| match why {
                Unread::Refused(_) => engine::Unread::Refused,
                // Stopped: nobody reads the answer.
                Unread::Skipped(_) | Unread::Stopped => engine::Unread::Failed,
                Unread::TimedOut | Unread::Crashed(_) => {
                    // Remembered now, so that the next run of the app skips it too.
                    let _ = self.session.save_skips();
                    engine::Unread::Failed
                }
                Unread::Unavailable(_) => engine::Unread::Unavailable,
            })
    }

    fn recall(
        &self,
        words: &[String],
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Option<Box<dyn engine::Recall>> {
        let found = self.index.get()?.find(words, self.parallel(), stop)?;
        Some(Box::new(Told(found)))
    }

    fn recall_id(&self, path: &std::path::Path, size: u64, modified: i64) -> u64 {
        content::index::Id::of(path, size, modified).0
    }

    fn recalls(&self) -> Vec<std::path::PathBuf> {
        let chosen = self.index.get().and_then(|_| chosen()).unwrap_or_default();
        let on = chosen.folders.into_iter().filter(|f| f.on);
        on.map(|f| f.path).collect()
    }

    fn rest(&self) {
        self.session.rest();
    }

    fn parallel(&self) -> usize {
        self.session.readers()
    }

    fn share_parallel(&self) -> usize {
        content::pool::SHARE_AT_ONCE
    }
}

/// What the kept words say of a search.
#[cfg(not(target_os = "android"))]
struct Told(content::index::Answer);

#[cfg(not(target_os = "android"))]
impl engine::Recall for Told {
    fn of(&self, id: u64) -> engine::Recalled {
        use content::index::{Id, Told};
        use engine::Recalled;
        match self.0.of(Id(id)) {
            Told::Unknown => Recalled::Unknown,
            Told::Lacks => Recalled::Lacks,
            Told::Holds => Recalled::Holds,
            Told::Scanned => Recalled::Scanned,
            Told::Unread => Recalled::Unread,
        }
    }
}

/// A file being read for a search (`Reader::searching`).
#[cfg(not(target_os = "android"))]
struct Reading<'a>(&'a Reader);

#[cfg(not(target_os = "android"))]
impl Reading<'_> {
    fn start(reader: &Reader) -> Reading<'_> {
        reader.searching.lock().unwrap().0 += 1;
        Reading(reader)
    }
}

#[cfg(not(target_os = "android"))]
impl Drop for Reading<'_> {
    fn drop(&mut self) {
        let mut searching = self.0.searching.lock().unwrap();
        searching.0 -= 1;
        searching.1 = Some(std::time::Instant::now());
    }
}
