//! A save folder on a network drive. Its server may stop answering, and then each call waits
//! for it, for a minute or for good. The writer saves a state before it publishes it, so the
//! index would stand still for as long. Here the calls are made on a thread of their own, and one
//! that gets nowhere for `PATIENCE` fails, as on a drive that is gone. Until the server answers
//! again, the calls after it fail nearly at once.

use super::disk::{Disk, Folder};
use super::file::Out;
use super::FolderLock;
use crate::keep_free::Meter;
use crate::source::Source;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a call may get nowhere: a NAS takes up to some ten seconds to start its disks.
pub(crate) const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 15 });
/// How long a server that did not answer last time is given, and what a call that failed may
/// take before its server counts as one.
const SHORT: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1000 });
/// Bytes written between two flushes: written but not flushed, they are in this computer's
/// memory still, and one flush of them all would take longer than `PATIENCE` on a slow link that
/// does get on. So little that a link of 150 kbit/s passes.
const FLUSH: usize = 256 << 10;

type Job = Box<dyn FnOnce(&mut Folder) + Send>;

/// A folder whose calls are made on a thread of their own (see the module).
pub(crate) struct Patient {
    dir: PathBuf,
    /// Until it is dropped.
    jobs: Option<Sender<Job>>,
    /// Its other end is dropped once the folder is let go of.
    let_go: Receiver<()>,
    /// A job is being done. After one was given up it still is, and none is added behind it.
    busy: Arc<AtomicBool>,
    /// Counts the steps done within a job.
    steps: Arc<AtomicU64>,
    /// The server did not answer: it is asked for a list before anything else.
    away: bool,
}

fn silent() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the network drive does not answer")
}

impl Patient {
    /// The folder `dir`, held by `lock` until the last job is done: also one that was given up,
    /// which would otherwise write over what the folder's next owner saves.
    pub(crate) fn new(dir: PathBuf, lock: Option<FolderLock>) -> io::Result<Patient> {
        let (jobs, work) = channel::<Job>();
        let (gone, let_go) = channel::<()>();
        let mut folder = Folder::new(dir.clone());
        // It ends once `jobs` is dropped.
        std::thread::Builder::new()
            .name("dizzy-save".into())
            .spawn(move || {
                work.into_iter().for_each(|job| job(&mut folder));
                drop((folder, lock));
                drop(gone);
            })?;
        Ok(Patient {
            dir,
            jobs: Some(jobs),
            let_go,
            busy: Arc::default(),
            steps: Arc::default(),
            away: false,
        })
    }

    /// `f` done on the thread, or an error once it has got nowhere for `wait`.
    fn within<T: Send + 'static>(
        &mut self,
        wait: Duration,
        f: impl FnOnce(&mut Folder) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(silent());
        }
        let (tx, rx) = channel();
        let busy = self.busy.clone();
        let job = move |folder: &mut Folder| {
            let r = f(folder);
            busy.store(false, Ordering::SeqCst);
            let _ = tx.send(r);
        };
        let jobs = self.jobs.as_ref().ok_or_else(silent)?;
        jobs.send(Box::new(job)).map_err(|_| silent())?;
        loop {
            let steps = self.steps.load(Ordering::SeqCst);
            match rx.recv_timeout(wait) {
                Ok(r) => return r,
                Err(RecvTimeoutError::Timeout) if self.steps.load(Ordering::SeqCst) != steps => {}
                Err(_) => return Err(silent()),
            }
        }
    }

    fn ask<T: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut Folder) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        if self.away {
            self.within(SHORT, |d| d.list())?;
            self.away = false;
        }
        let since = Instant::now();
        let r = self.within(PATIENCE, f);
        self.away = r.is_err() && since.elapsed() >= SHORT;
        r
    }
}

impl Drop for Patient {
    /// Waits for the folder to be let go of, so that whoever opens it next finds it free.
    fn drop(&mut self) {
        self.jobs = None;
        let _ = self
            .let_go
            .recv_timeout(if self.away { SHORT } else { PATIENCE });
    }
}

/// A file being written, a job for each call.
struct Writing<'a> {
    on: &'a mut Patient,
    file: Arc<Mutex<(File, Meter)>>,
    unflushed: usize,
}

impl Writing<'_> {
    fn ask<T: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut File, &mut Meter) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let file = self.file.clone();
        self.on.ask(move |_| {
            let mut held = file.lock().unwrap_or_else(PoisonError::into_inner);
            let (file, meter) = &mut *held;
            f(file, meter)
        })
    }
}

impl Out for Writing<'_> {
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        self.unflushed += data.len();
        let flush = self.unflushed >= FLUSH;
        if flush {
            self.unflushed = 0;
        }
        let data = data.to_vec();
        self.ask(move |file, meter| {
            meter.add(data.len())?;
            file.write_at(at, &data)?;
            if flush {
                file.sync_data()?;
            }
            Ok(())
        })
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut read = vec![0; buf.len()];
        let read = self.ask(move |file, _| file.read_at(at, &mut read).map(|()| read))?;
        buf.copy_from_slice(&read);
        Ok(())
    }
}

impl Disk for Patient {
    fn read(&mut self, name: &str) -> io::Result<Vec<u8>> {
        let (name, steps) = (self.dir.join(name), self.steps.clone());
        self.ask(move |_| {
            use std::io::Read;
            let (mut file, mut all) = (File::open(name)?, Vec::new());
            while (&mut file).take(FLUSH as u64).read_to_end(&mut all)? > 0 {
                steps.fetch_add(1, Ordering::SeqCst);
            }
            Ok(all)
        })
    }

    fn source(&mut self, name: &str) -> io::Result<Box<dyn Source>> {
        let name = name.to_string();
        self.ask(move |d| d.source(&name))
    }

    fn list(&mut self) -> io::Result<Vec<String>> {
        self.ask(|d| d.list())
    }

    fn write_synced(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        let (name, data, steps) = (name.to_string(), data.to_vec(), self.steps.clone());
        let path = self.dir.join(&name);
        self.ask(move |d| {
            d.close(&name);
            let mut file = File::create(path)?;
            for part in data.chunks(FLUSH) {
                file.write_all(part)?;
                file.sync_data()?;
                steps.fetch_add(1, Ordering::SeqCst);
            }
            file.sync_all()
        })
    }

    fn write_with(
        &mut self,
        name: &str,
        f: &mut dyn FnMut(&mut dyn Out) -> io::Result<()>,
    ) -> io::Result<()> {
        let (name, dir) = (name.to_string(), self.dir.clone());
        let file = self.ask(move |d| {
            d.close(&name);
            let mut o = OpenOptions::new();
            o.read(true).write(true).create(true).truncate(true);
            Ok((o.open(dir.join(name))?, Meter::new(&dir)))
        })?;
        let mut out = Writing {
            on: self,
            file: Arc::new(Mutex::new(file)),
            unflushed: 0,
        };
        f(&mut out)?;
        // Closed there too.
        let file = out.file;
        self.ask(move |_| {
            let held = file.lock().unwrap_or_else(PoisonError::into_inner);
            held.0.sync_all()
        })
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        let (from, to) = (from.to_string(), to.to_string());
        self.ask(move |d| d.rename(&from, &to))
    }

    fn remove(&mut self, name: &str) -> io::Result<()> {
        let name = name.to_string();
        self.ask(move |d| d.remove(&name))
    }

    fn sync_dir(&mut self) -> io::Result<()> {
        self.ask(|d| d.sync_dir())
    }

    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        let (name, data) = (name.to_string(), data.to_vec());
        self.ask(move |d| d.append(&name, &data))
    }

    fn sync(&mut self, name: &str) -> io::Result<()> {
        let name = name.to_string();
        self.ask(move |d| d.sync(&name))
    }

    fn close(&mut self, name: &str) {
        let name = name.to_string();
        // Closing writes what is left, and waits for the server too.
        let _ = self.ask(move |d| {
            d.close(&name);
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_does_what_a_folder_does() {
        let dir = testkit::TempDir::new();
        let mut p = Patient::new(dir.to_path_buf(), None).unwrap();
        let big: Vec<u8> = (0..FLUSH * 2 + 7).map(|i| i as u8).collect();
        p.write_synced("a", &big).unwrap();
        assert!(p.read("a").unwrap() == big);
        p.write_with("b", &mut |out| {
            out.write_at(3, b"def")?;
            out.write_at(0, b"abc")?;
            let mut back = [0; 2];
            out.read_at(2, &mut back)?;
            out.write_at(6, &back)
        })
        .unwrap();
        p.append("b", b"!").unwrap();
        p.sync("b").unwrap();
        p.rename("b", "c").unwrap();
        p.remove("a").unwrap();
        p.sync_dir().unwrap();
        assert_eq!(p.list().unwrap(), ["c"]);
        assert_eq!(p.read("c").unwrap(), b"abcdefcd!");
        assert_eq!(p.source("c").unwrap().len(), 9);
        let gone = p.read("a").unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    /// A call that hangs fails in time, those after it at once, and all is as before when the
    /// server is back. What was given up is done by then, before anything asked later.
    #[test]
    fn a_server_that_hangs_is_waited_for_once() {
        let dir = testkit::TempDir::new();
        let mut p = Patient::new(dir.to_path_buf(), None).unwrap();
        let (back, hung) = channel::<()>();
        let r = p.ask(move |d| {
            let _ = hung.recv();
            d.write_synced("late", b"old")
        });
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let since = Instant::now();
        for _ in 0..50 {
            assert!(p.write_synced("late", b"lost").is_err());
        }
        assert!(since.elapsed() < PATIENCE);
        drop(back);
        let until = Instant::now() + Duration::from_secs(20);
        while p.write_synced("late", b"new").is_err() {
            assert!(Instant::now() < until);
        }
        assert_eq!(p.read("late").unwrap(), b"new");
    }

    /// What was given up still holds the folder.
    #[test]
    fn the_folder_is_let_go_of_after_the_last_job() {
        let dir = testkit::TempDir::new();
        let lock = || super::super::lock_folder(&dir);
        let mut p = Patient::new(dir.to_path_buf(), Some(lock().unwrap())).unwrap();
        let (back, hung) = channel::<()>();
        assert!(p.ask(move |_| Ok(hung.recv().is_ok())).is_err());
        drop(p);
        assert!(lock().is_err());
        drop(back);
        let until = Instant::now() + Duration::from_secs(20);
        while lock().is_err() {
            assert!(Instant::now() < until);
        }
        drop(Patient::new(dir.to_path_buf(), Some(lock().unwrap())).unwrap());
        assert!(lock().is_ok());
    }

    /// Long work that goes on is not given up.
    #[test]
    fn slow_is_not_silent() {
        let dir = testkit::TempDir::new();
        let mut p = Patient::new(dir.to_path_buf(), None).unwrap();
        let steps = p.steps.clone();
        let r = p.ask(move |_| {
            for _ in 0..8 {
                std::thread::sleep(PATIENCE / 4);
                steps.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        });
        assert!(r.is_ok());
    }
}
