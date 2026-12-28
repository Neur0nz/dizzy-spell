//! Saved files opened for positioned reads (`Source`), and the read trace benchmarks record.
//! Below the pager, which reads every paged section through a `Source`, and the store, which
//! opens them.

use std::fs::File;
use std::io;
use std::path::PathBuf;

use crate::device::{ReadKind, TracedRead};
use crate::spill::read_exact_at;
use std::time::Instant;

/// A file opened for positioned reads.
pub(crate) trait Source: Send + Sync {
    /// The file's length when it was opened.
    fn len(&self) -> u64;
    /// Fill `buf` from offset `at`; fails if the file ends first.
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Another handle to the same file for the pager, whose reads are whole 4 KiB pages at page
    /// offsets into page-aligned buffers: on Windows, where reads through one handle wait for
    /// each other, unbuffered. `None` on Unix, where one handle serves every thread at once.
    fn reopen(&self) -> io::Result<Option<Box<dyn Source>>>;
}

impl Source for Vec<u8> {
    fn len(&self) -> u64 {
        Vec::len(self) as u64
    }

    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let a = usize::try_from(at).unwrap_or(usize::MAX);
        match a.checked_add(buf.len()).and_then(|b| self.get(a..b)) {
            Some(src) => {
                buf.copy_from_slice(src);
                Ok(())
            }
            None => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }

    fn reopen(&self) -> io::Result<Option<Box<dyn Source>>> {
        Ok(None)
    }
}

/// Reads of saved files, recorded while `trace_reads` is on: for benchmarks that model a
/// device (a hard drive's seeks, `crate::device::replay`) from what was read, when, by which
/// thread and why.
static TRACING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The reads recorded, and when the trace started.
static TRACE: std::sync::Mutex<(Vec<TracedRead>, Option<Instant>)> =
    std::sync::Mutex::new((Vec::new(), None));
static NEXT_WORKER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

thread_local! {
    /// Why this thread reads now: set by the pager around its reads while tracing.
    static KIND: std::cell::Cell<ReadKind> = const { std::cell::Cell::new(ReadKind::Other) };
    /// This thread's number in traces.
    static WORKER: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}

/// Whether reads are being traced.
pub(crate) fn tracing() -> bool {
    TRACING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Record the calling thread's next reads as `kind` (the pager, while `tracing`).
pub(crate) fn read_kind(kind: ReadKind) {
    KIND.with(|k| k.set(kind));
}

/// Start recording every read of a saved file (`true`), or stop; either way returns the reads
/// recorded so far as (file, offset, length), in the order they were issued, and forgets them.
/// For benchmarks.
#[doc(hidden)]
pub fn trace_reads(on: bool) -> Vec<(PathBuf, u64, u64)> {
    trace_reads_timed(on)
        .into_iter()
        .map(|r| (r.file, r.at, r.len))
        .collect()
}

/// As `trace_reads`, with each read's issue and completion time (from the start of the
/// trace, real time on this machine), thread and kind (demand, read-ahead, sweep or other),
/// in the order issued. A trace started anew counts its times from then.
#[doc(hidden)]
pub fn trace_reads_timed(on: bool) -> Vec<TracedRead> {
    let mut t = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    TRACING.store(on, std::sync::atomic::Ordering::SeqCst);
    let mut reads = std::mem::take(&mut t.0);
    t.1 = on.then(Instant::now);
    reads.sort_by_key(|r| r.issued_ns);
    reads
}

/// Record one read of `path` made by `read`, while tracing.
fn traced(
    path: &std::path::Path,
    at: u64,
    len: u64,
    read: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let Some(start) = TRACE.lock().unwrap_or_else(|e| e.into_inner()).1 else {
        return read();
    };
    let issued = start.elapsed().as_nanos() as u64;
    let r = read();
    let done = start.elapsed().as_nanos() as u64;
    let worker = WORKER.with(|w| {
        if w.get() == u32::MAX {
            w.set(NEXT_WORKER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        }
        w.get()
    });
    let mut t = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    // A read that straddled a restart of the trace is left out.
    if t.1 == Some(start) {
        t.0.push(TracedRead {
            issued_ns: issued,
            done_ns: done,
            worker,
            kind: KIND.with(std::cell::Cell::get),
            file: path.to_path_buf(),
            at,
            len,
        });
    }
    r
}

/// A real file opened for positioned reads.
pub(crate) fn open_source(path: PathBuf) -> io::Result<Box<dyn Source>> {
    Ok(Box::new(FileSource::open(path)?))
}

/// A scratch file already open, with no name (`spill::scratch_file`).
pub(crate) fn scratch_source(file: File) -> io::Result<Box<dyn Source>> {
    let len = file.metadata()?.len();
    Ok(Box::new(FileSource {
        file,
        len,
        path: PathBuf::new(),
    }))
}

/// A real file, read with positioned reads. A scratch file has an empty path.
struct FileSource {
    file: File,
    len: u64,
    path: PathBuf,
}

impl FileSource {
    fn open(path: PathBuf) -> io::Result<FileSource> {
        let file = File::open(&path)?;
        let len = file.metadata()?.len();
        Ok(FileSource { file, len, path })
    }
}

impl Source for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        if tracing() {
            let len = buf.len() as u64;
            let path = self.path.clone();
            return traced(&path, at, len, || read_exact_at(&self.file, buf, at));
        }
        read_exact_at(&self.file, buf, at)
    }

    #[cfg(not(windows))]
    fn reopen(&self) -> io::Result<Option<Box<dyn Source>>> {
        Ok(None)
    }

    #[cfg(windows)]
    fn reopen(&self) -> io::Result<Option<Box<dyn Source>>> {
        /// Pages read through it skip the file cache.
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        let file = if self.path.as_os_str().is_empty() {
            self.file.try_clone()?
        } else {
            // The default share mode already lets the store remove or replace the file while
            // it is open.
            let mut o = std::fs::OpenOptions::new();
            std::os::windows::fs::OpenOptionsExt::custom_flags(&mut o, FILE_FLAG_NO_BUFFERING);
            match o.read(true).open(&self.path) {
                Ok(f) => f,
                // Removed from the folder since (a newer save): a second handle to the open file.
                Err(_) => self.file.try_clone()?,
            }
        };
        Ok(Some(Box::new(FileSource {
            file,
            len: self.len,
            path: self.path.clone(),
        })))
    }
}
