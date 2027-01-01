//! The few file operations the store needs, behind a trait so that tests can crash a model of a
//! disk at any point and look at what survived.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;

use super::file::Out;
use crate::keep_free::Meter;
use crate::source::{open_source, Source};

/// A folder of files, as the store uses it. Names are plain file names, never paths.
pub(crate) trait Disk: Send {
    fn read(&mut self, name: &str) -> io::Result<Vec<u8>>;
    /// Open `name` for positioned reads.
    fn source(&mut self, name: &str) -> io::Result<Box<dyn Source>>;
    fn list(&mut self) -> io::Result<Vec<String>>;
    /// Create or replace `name` holding `data`, and make its contents durable. Its directory
    /// entry is durable only after `sync_dir`.
    fn write_synced(&mut self, name: &str, data: &[u8]) -> io::Result<()>;
    /// `write_synced` of the file `f` writes to an `Out`, positioned: written to the file as
    /// `f` goes where the disk allows, so that a large file is never held whole.
    fn write_with(
        &mut self,
        name: &str,
        f: &mut dyn FnMut(&mut dyn Out) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut v = Vec::new();
        f(&mut v)?;
        self.write_synced(name, &v)
    }
    /// Replace `to` with `from` in one step.
    fn rename(&mut self, from: &str, to: &str) -> io::Result<()>;
    fn remove(&mut self, name: &str) -> io::Result<()>;
    /// Make the creations, renames and removals so far durable.
    fn sync_dir(&mut self) -> io::Result<()>;
    /// Add to the end of an existing file. Not durable until `sync`.
    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()>;
    fn sync(&mut self, name: &str) -> io::Result<()>;
    /// Forget open handles to `name`, before it is removed or after its last use.
    fn close(&mut self, name: &str);
}

/// Make the changes to the folder `dir` itself durable, where the system can. Windows cannot
/// open a folder to flush it, and NTFS journals its renames; a network file system may have no
/// such call (`InvalidInput`, `Unsupported`), and its server sees to it.
pub(crate) fn sync_folder(dir: &std::path::Path) -> io::Result<()> {
    #[cfg(unix)]
    match File::open(dir)?.sync_all() {
        Err(e)
            if !matches!(
                e.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            return Err(e)
        }
        _ => {}
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// The real folder.
pub(crate) struct Folder {
    dir: PathBuf,
    open: HashMap<String, File>,
}

impl Folder {
    pub(crate) fn new(dir: PathBuf) -> Folder {
        Folder {
            dir,
            open: HashMap::new(),
        }
    }

    fn handle(&mut self, name: &str) -> io::Result<&mut File> {
        if !self.open.contains_key(name) {
            let f = OpenOptions::new().append(true).open(self.dir.join(name))?;
            self.open.insert(name.to_string(), f);
        }
        Ok(self.open.get_mut(name).expect("just opened"))
    }
}

/// A store file, leaving its drive's floor free (`keep_free`).
struct MeteredOut<'a>(&'a mut File, Meter);

impl Out for MeteredOut<'_> {
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        self.1.add(data.len())?;
        self.0.write_at(at, data)
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(at, buf)
    }
}

impl Disk for Folder {
    fn read(&mut self, name: &str) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        File::open(self.dir.join(name))?.read_to_end(&mut v)?;
        Ok(v)
    }

    fn source(&mut self, name: &str) -> io::Result<Box<dyn Source>> {
        open_source(self.dir.join(name))
    }

    fn list(&mut self) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        for e in fs::read_dir(&self.dir)? {
            let e = e?;
            if let Ok(name) = e.file_name().into_string() {
                out.push(name);
            }
        }
        Ok(out)
    }

    fn write_synced(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.close(name);
        let mut f = File::create(self.dir.join(name))?;
        f.write_all(data)?;
        f.sync_all()
    }

    fn write_with(
        &mut self,
        name: &str,
        f: &mut dyn FnMut(&mut dyn Out) -> io::Result<()>,
    ) -> io::Result<()> {
        self.close(name);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(self.dir.join(name))?;
        f(&mut MeteredOut(&mut file, Meter::new(&self.dir)))?;
        file.sync_all()
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        self.close(from);
        self.close(to);
        fs::rename(self.dir.join(from), self.dir.join(to))
    }

    fn remove(&mut self, name: &str) -> io::Result<()> {
        self.close(name);
        match fs::remove_file(self.dir.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }

    fn sync_dir(&mut self) -> io::Result<()> {
        sync_folder(&self.dir)
    }

    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.handle(name)?.write_all(data)
    }

    fn sync(&mut self, name: &str) -> io::Result<()> {
        self.handle(name)?.sync_data()
    }

    fn close(&mut self, name: &str) {
        self.open.remove(name);
    }
}

#[cfg(any(test, feature = "fuzzing"))]
#[allow(dead_code)]
pub(crate) mod model {
    //! A disk that can crash. Each file's contents are durable up to its last sync; directory
    //! changes are durable up to the last `sync_dir`. A crash keeps the durable state, then a
    //! random prefix of the directory changes since, and for each file a random prefix of what
    //! was written since its last sync, possibly with one byte damaged.

    use super::Disk;
    use std::collections::HashMap;
    use std::io;
    use std::sync::{Arc, Mutex};

    /// The bytes are shared by every copy of the disk until one writes: the tests copy whole
    /// disks to damage a bit or crash at a write, and copying the bytes was half their time.
    #[derive(Clone, Default)]
    struct Inode {
        durable: Arc<Vec<u8>>,
        data: Arc<Vec<u8>>,
    }

    #[derive(Clone)]
    enum DirOp {
        Link(String, usize),
        Unlink(String),
    }

    #[derive(Clone, Default)]
    pub(crate) struct State {
        inodes: Vec<Inode>,
        dir: HashMap<String, usize>,
        durable_dir: HashMap<String, usize>,
        pending: Vec<DirOp>,
        /// Mutating operations left before every one fails, like a full disk.
        pub(crate) budget: Option<usize>,
        /// The budget is the drive's room: what takes none (removals, making the folder's
        /// changes durable) goes on without it.
        pub(crate) only_room: bool,
        /// Nothing can be removed, as when another program holds every file open on Windows.
        pub(crate) held: bool,
        pub(crate) ops: usize,
    }

    /// A handle to a shared state, so a test keeps it after the store has dropped its handle.
    #[derive(Clone, Default)]
    pub(crate) struct Model(pub(crate) Arc<Mutex<State>>);

    fn apply(dir: &mut HashMap<String, usize>, op: &DirOp) {
        match op {
            DirOp::Link(n, i) => {
                dir.insert(n.clone(), *i);
            }
            DirOp::Unlink(n) => {
                dir.remove(n);
            }
        }
    }

    impl State {
        fn spend(&mut self) -> io::Result<()> {
            self.ops += 1;
            match &mut self.budget {
                Some(0) => Err(io::Error::other("the model disk is full")),
                Some(n) => {
                    *n -= 1;
                    Ok(())
                }
                None => Ok(()),
            }
        }

        fn op(&mut self, op: DirOp) {
            apply(&mut self.dir, &op);
            self.pending.push(op);
        }

        /// Empty every file no name can reach any more, now or after a crash: not in the
        /// directory, not in its durable copy, not linked by a change still pending. The
        /// model never forgets a file otherwise, and every copy and crash cloned all the
        /// removed ones: 175 of the 254 MB that `nothing_lost_opens_...` held (2026-12-06).
        fn forget_unreachable(&mut self) {
            let mut live = vec![false; self.inodes.len()];
            for &i in self.dir.values().chain(self.durable_dir.values()) {
                live[i] = true;
            }
            for op in &self.pending {
                if let DirOp::Link(_, i) = op {
                    live[*i] = true;
                }
            }
            for (f, live) in self.inodes.iter_mut().zip(live) {
                if !live {
                    *f = Inode::default();
                }
            }
        }

        fn inode(&self, name: &str) -> io::Result<usize> {
            self.dir
                .get(name)
                .copied()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, name.to_string()))
        }
    }

    impl Model {
        /// The state after a crash, drawn with `rand` (a source of numbers below its argument).
        pub(crate) fn crash(&self, rand: &mut dyn FnMut(usize) -> usize) -> Model {
            let s = self.0.lock().unwrap();
            let mut dir = s.durable_dir.clone();
            let keep = rand(s.pending.len() + 1);
            for op in &s.pending[..keep] {
                apply(&mut dir, op);
            }
            let inodes = s
                .inodes
                .iter()
                .map(|f| {
                    let mut data = f.durable.clone();
                    if f.data.len() > f.durable.len() && f.data.starts_with(&f.durable) {
                        let extra = &f.data[f.durable.len()..];
                        let n = rand(extra.len() + 1);
                        let data = Arc::make_mut(&mut data);
                        data.extend_from_slice(&extra[..n]);
                        if n > 0 && rand(4) == 0 {
                            let i = data.len() - 1 - rand(n);
                            data[i] ^= 1 << rand(8);
                        }
                    }
                    Inode {
                        durable: data.clone(),
                        data,
                    }
                })
                .collect();
            let mut after = State {
                inodes,
                durable_dir: dir.clone(),
                dir,
                pending: Vec::new(),
                budget: None,
                only_room: false,
                held: false,
                ops: 0,
            };
            after.forget_unreachable();
            Model(Arc::new(Mutex::new(after)))
        }

        /// The state as if every write had reached the disk: a crash that lost nothing.
        pub(crate) fn clean_copy(&self) -> Model {
            let s = self.0.lock().unwrap();
            let mut s = s.clone();
            for f in &mut s.inodes {
                f.durable = f.data.clone();
            }
            s.durable_dir = s.dir.clone();
            s.pending.clear();
            s.budget = None;
            s.forget_unreachable();
            Model(Arc::new(Mutex::new(s)))
        }

        pub(crate) fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = self.0.lock().unwrap().dir.keys().cloned().collect();
            v.sort();
            v
        }

        /// Replace a file's contents in place, for tests that damage files.
        pub(crate) fn poke(&self, name: &str, f: impl FnOnce(&mut Vec<u8>)) {
            let mut s = self.0.lock().unwrap();
            let i = s.dir[name];
            f(Arc::make_mut(&mut s.inodes[i].data));
            let d = s.inodes[i].data.clone();
            s.inodes[i].durable = d;
        }

        pub(crate) fn set_budget(&self, budget: Option<usize>) {
            self.0.lock().unwrap().budget = budget;
        }
    }

    impl Disk for Model {
        fn read(&mut self, name: &str) -> io::Result<Vec<u8>> {
            let s = self.0.lock().unwrap();
            Ok(s.inodes[s.inode(name)?].data.to_vec())
        }

        fn source(&mut self, name: &str) -> io::Result<Box<dyn super::Source>> {
            Ok(Box::new(self.read(name)?))
        }

        fn list(&mut self) -> io::Result<Vec<String>> {
            Ok(self.0.lock().unwrap().dir.keys().cloned().collect())
        }

        fn write_synced(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
            let mut s = self.0.lock().unwrap();
            s.spend()?;
            let data = Arc::new(data.to_vec());
            s.inodes.push(Inode {
                durable: data.clone(),
                data,
            });
            let i = s.inodes.len() - 1;
            s.op(DirOp::Link(name.to_string(), i));
            Ok(())
        }

        fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
            let mut s = self.0.lock().unwrap();
            s.spend()?;
            let i = s.inode(from)?;
            s.op(DirOp::Link(to.to_string(), i));
            s.op(DirOp::Unlink(from.to_string()));
            s.forget_unreachable();
            Ok(())
        }

        fn remove(&mut self, name: &str) -> io::Result<()> {
            let mut s = self.0.lock().unwrap();
            if !s.only_room {
                s.spend()?;
            }
            if s.dir.contains_key(name) {
                if s.held {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                s.op(DirOp::Unlink(name.to_string()));
                s.forget_unreachable();
            }
            Ok(())
        }

        fn sync_dir(&mut self) -> io::Result<()> {
            let mut s = self.0.lock().unwrap();
            if !s.only_room {
                s.spend()?;
            }
            s.durable_dir = s.dir.clone();
            s.pending.clear();
            s.forget_unreachable();
            Ok(())
        }

        fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
            let mut s = self.0.lock().unwrap();
            s.spend()?;
            let i = s.inode(name)?;
            Arc::make_mut(&mut s.inodes[i].data).extend_from_slice(data);
            Ok(())
        }

        fn sync(&mut self, name: &str) -> io::Result<()> {
            let mut s = self.0.lock().unwrap();
            s.spend()?;
            let i = s.inode(name)?;
            s.inodes[i].durable = s.inodes[i].data.clone();
            Ok(())
        }

        fn close(&mut self, _name: &str) {}
    }
}
