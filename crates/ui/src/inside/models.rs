//! The models that scanned pages are read with (`appcore::inside::Scans`): files fetched once a
//! language is chosen, and kept beside the index of words.
//!
//! `curl` fetches them, which Windows and nearly every Linux desktop come with: so the app has no
//! network code of its own for it, and trusts the certificates the system does. What came is checked against its SHA-256. A file put there by hand is taken as it is,
//! for a computer that is not online.

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use appcore::inside::{Language, Model};
use sha2::{Digest, Sha256};

/// Until a model that could not be fetched is tried again by itself.
const TRY_AGAIN: Duration = Duration::from_secs(600);

/// Fetches a language's model to a path, or says why it cannot.
pub type Fetch = fn(&Language, &Path) -> Result<(), String>;

pub struct Models {
    pub dir: PathBuf,
    fetch: Fetch,
    /// Those being fetched, and those that could not be.
    state: Mutex<HashMap<&'static str, State>>,
}

enum State {
    Coming,
    Failed(Instant, String),
}

impl Models {
    pub fn new(dir: PathBuf, fetch: Fetch) -> Models {
        Models {
            dir,
            fetch,
            state: Mutex::default(),
        }
    }

    pub fn path(&self, language: &Language) -> PathBuf {
        self.dir.join(language.file())
    }

    pub fn here(&self, language: &Language) -> bool {
        self.path(language).is_file()
    }

    pub fn of(&self, language: &Language) -> Model {
        match self.state.lock().unwrap().get(language.model) {
            Some(State::Coming) => {
                let came = std::fs::metadata(self.part(language));
                Model::Coming(came.map_or(0, |m| m.len()))
            }
            _ if self.here(language) => Model::Here,
            Some(State::Failed(_, why)) => Model::Failed(why.clone()),
            None => Model::Coming(0),
        }
    }

    /// Where a model is while it comes.
    fn part(&self, language: &Language) -> PathBuf {
        self.path(language).with_extension("part")
    }

    /// Forget what could not be fetched, so that it is tried again at once.
    pub fn try_again(&self) {
        let mut state = self.state.lock().unwrap();
        state.retain(|_, s| matches!(s, State::Coming));
    }

    /// Fetch those that are not here, one after another in the background, and call `done` after
    /// each.
    pub fn get(
        self: &Arc<Self>,
        languages: &[&'static Language],
        done: impl Fn() + Send + 'static,
    ) {
        let mut state = self.state.lock().unwrap();
        let mut missing = languages.to_vec();
        missing.retain(|l| {
            !self.here(l)
                && match state.get(l.model) {
                    Some(State::Coming) => false,
                    Some(State::Failed(at, _)) => at.elapsed() >= TRY_AGAIN,
                    None => true,
                }
        });
        for l in &missing {
            state.insert(l.model, State::Coming);
        }
        drop(state);
        if missing.is_empty() {
            return;
        }
        let models = self.clone();
        oskit::spawn("models", move || {
            for l in missing {
                let got = models.bring(l);
                let mut state = models.state.lock().unwrap();
                match got {
                    Ok(()) => state.remove(l.model),
                    Err(why) => state.insert(l.model, State::Failed(Instant::now(), why)),
                };
                drop(state);
                done();
            }
        });
    }

    fn bring(&self, language: &Language) -> Result<(), String> {
        let part = self.part(language);
        let kept = |e: io::Error| format!("It cannot be kept: {e}");
        std::fs::create_dir_all(&self.dir).map_err(kept)?;
        let got = (self.fetch)(language, &part).and_then(|()| {
            match sum(&part).map_err(kept)? == language.sha256 {
                true => std::fs::rename(&part, self.path(language)).map_err(kept),
                false => Err("What came is not what was asked for".into()),
            }
        });
        if got.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        got
    }
}

/// The SHA-256 of a file, as text.
fn sum(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let (mut sha, mut buf) = (Sha256::new(), vec![0; 64 << 10]);
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(sha.finalize().iter().map(|b| format!("{b:02x}")).collect()),
            n => sha.update(&buf[..n]),
        }
    }
}

/// Fetch from where the language's model is published.
pub fn download(language: &Language, to: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let mut curl = {
        use std::os::windows::process::CommandExt;
        // Windows' own, not another that the search for programs finds first.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut c = Command::new(Path::new(&root).join(r"System32\curl.exe"));
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(windows))]
    let mut curl = Command::new("curl");
    // By its name alone: some versions for Windows lose letters of a path that are not of the
    // system's code page.
    if let (Some(dir), Some(name)) = (to.parent(), to.file_name()) {
        curl.current_dir(dir).arg("--output").arg(name);
    }
    curl.args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--retry", "2"])
        .args(["--connect-timeout", "20", "--max-time", "1200"])
        // What it is published as has that size, so more is something else.
        .args(["--max-filesize", &language.bytes.to_string()])
        .arg(language.url())
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    let out = curl.output().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "This needs the program curl, which is not installed".into(),
        _ => format!("curl does not start: {e}"),
    })?;
    if out.status.success() {
        return Ok(());
    }
    // "curl: (6) Could not resolve host: github.com"
    let said = String::from_utf8_lossy(&out.stderr);
    let why = said.lines().rfind(|l| !l.trim().is_empty());
    let why = why.map(|l| l.strip_prefix("curl: ").unwrap_or(l).trim());
    Err(format!(
        "The download failed: {}",
        why.unwrap_or("no reason given")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::inside::LANGUAGES;
    use std::sync::mpsc::channel;

    /// What the made-up language's model holds, and its sum.
    const MODEL: &[u8] = b"model";
    static KLINGON: Language = Language {
        name: "Klingon",
        code: "xx",
        model: "tlh",
        bytes: MODEL.len() as u64,
        sha256: "9372c470eeadd5ecd9c3c74c2b3cb633f8e2f2fad799250a0f70d652b6b825e4",
    };

    fn get(fetch: Fetch) -> (testkit::TempDir, Arc<Models>) {
        let dir = testkit::TempDir::new();
        let models = Arc::new(Models::new(dir.join("models"), fetch));
        let (tell, done) = channel();
        models.get(&[&KLINGON], move || tell.send(()).unwrap());
        done.recv().unwrap();
        (dir, models)
    }

    #[test]
    fn a_model_is_kept_once_it_is_what_was_asked_for() {
        let (_dir, models) = get(|_, to| std::fs::write(to, MODEL).map_err(|e| e.to_string()));
        assert_eq!(models.of(&KLINGON), Model::Here);
        assert_eq!(std::fs::read(models.path(&KLINGON)).unwrap(), MODEL);
        // It is there: nothing is fetched, and nobody told.
        models.get(&[&KLINGON], || panic!("fetched again"));

        let (_dir, models) = get(|_, to| std::fs::write(to, "a page").map_err(|e| e.to_string()));
        assert!(matches!(models.of(&KLINGON), Model::Failed(_)));
        assert_eq!(std::fs::read_dir(&models.dir).unwrap().count(), 0);
    }

    #[test]
    fn one_that_failed_is_tried_again_when_asked() {
        let (_dir, models) = get(|_, _| Err("no network".into()));
        assert_eq!(models.of(&KLINGON), Model::Failed("no network".into()));
        models.get(&[&KLINGON], || panic!("tried too soon"));
        models.try_again();
        let (tell, done) = channel();
        models.get(&[&KLINGON], move || tell.send(()).unwrap());
        done.recv().unwrap();
    }

    /// From where they are published: `cargo test -p dizzy-ui --lib models:: -- --ignored`.
    #[test]
    #[ignore = "asks the network"]
    fn the_models_are_where_they_are_said_to_be() {
        let dir = testkit::TempDir::new();
        let models = Models::new(dir.to_path_buf(), download);
        for l in LANGUAGES {
            assert_eq!(models.bring(l), Ok(()), "{}", l.name);
        }
    }
}
