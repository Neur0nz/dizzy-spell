//! Archive listings: names, sizes and dates, never the contents.
//!
//! A zip keeps its listing in one table at the end, so any page of it costs one read. A tar is
//! a chain of headers: a plain tar seeks from header to header, a compressed one has to inflate
//! everything before the entries it shows, so it stops after [`crate::MAX_INFLATE`] bytes.
//! 7z and RAR are not read (no maintained pure-Rust reader that is small enough).

use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::{Error, Result, MAX_INFLATE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
    /// A single gzipped file: its stored name and size, from the header and trailer.
    Gz,
}

impl Format {
    pub fn from_name(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        let (_, ext) = name.rsplit_once('.')?;
        Some(match ext {
            "zip" | "jar" | "war" | "ear" | "apk" | "aab" | "xpi" | "crx" | "nupkg" | "whl"
            | "vsix" | "appx" | "msix" | "ipa" | "epub" | "cbz" | "kmz" => Format::Zip,
            "tar" => Format::Tar,
            "tgz" | "taz" => Format::TarGz,
            "gz" if name.ends_with(".tar.gz") => Format::TarGz,
            "gz" => Format::Gz,
            _ => return None,
        })
    }
}

/// When an entry last changed, as the archive stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Seconds since 1970 in UTC (tar, gzip).
    Unix(i64),
    /// A wall-clock time with no zone (zip's DOS time).
    Local {
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The path inside the archive, with `/` between parts and no trailing slash.
    pub path: String,
    pub dir: bool,
    /// Unpacked size in bytes.
    pub size: u64,
    /// Packed size, where the format keeps one per entry (zip).
    pub packed: Option<u64>,
    pub modified: Option<When>,
    pub encrypted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Index of the first entry in `entries`.
    pub first: usize,
    /// Entries in the whole archive, when known without reading it all (zip), or when the read
    /// reached the end.
    pub total: Option<usize>,
    /// A compressed tar stopped at [`MAX_INFLATE`]: entries past that are not counted.
    pub cut_short: bool,
}

/// Up to `max` entries from entry `first` on.
pub fn list(path: &Path, format: Format, first: usize, max: usize) -> Result<Listing> {
    crate::guarded(|| {
        crate::file_len(path)?;
        let f = std::fs::File::open(path)?;
        match format {
            Format::Zip => zip_list(BufReader::new(f), first, max),
            Format::Tar => {
                let mut a = tar::Archive::new(BufReader::new(f));
                tar_list(a.entries_with_seek()?, first, max, &Cap::default())
            }
            Format::TarGz => tgz_list(f, first, max, MAX_INFLATE),
            Format::Gz => gz_one(path, f),
        }
    })
}

fn zip_list<R: Read + Seek>(r: R, first: usize, max: usize) -> Result<Listing> {
    let z = zip::ZipArchive::new(r)?;
    let total = z.len();
    let mut entries = Vec::with_capacity(max.min(total.saturating_sub(first)));
    for i in first..total.min(first.saturating_add(max)) {
        let e = z.by_index_data(i)?;
        let raw = e
            .name()
            .map(|n| n.into_owned())
            .unwrap_or_else(|_| "?".into());
        let dir = e.is_dir();
        entries.push(Entry {
            path: raw.trim_end_matches('/').to_string(),
            dir,
            size: e.size(),
            packed: Some(e.compressed_size()),
            modified: e.last_modified().map(|t| When::Local {
                year: t.year(),
                month: t.month(),
                day: t.day(),
                hour: t.hour(),
                minute: t.minute(),
            }),
            encrypted: e.encrypted(),
        });
    }
    Ok(Listing {
        entries,
        first,
        total: Some(total),
        cut_short: false,
    })
}

/// Whether a [`Capped`] reader reached its cap.
#[derive(Clone, Default)]
struct Cap(std::rc::Rc<std::cell::Cell<bool>>);

/// A reader that fails once `left` bytes have been read, and says so in its [`Cap`].
struct Capped<R> {
    inner: R,
    left: u64,
    cap: Cap,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            self.cap.0.set(true);
            return Err(std::io::Error::other("preview inflate cap"));
        }
        let n = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let got = self.inner.read(&mut buf[..n])?;
        self.left -= got as u64;
        Ok(got)
    }
}

fn tgz_list(f: std::fs::File, first: usize, max: usize, cap_bytes: u64) -> Result<Listing> {
    let cap = Cap::default();
    let gz = Capped {
        inner: flate2::read::MultiGzDecoder::new(BufReader::new(f)),
        left: cap_bytes,
        cap: cap.clone(),
    };
    let mut a = tar::Archive::new(gz);
    let it = a.entries()?;
    tar_list(it, first, max, &cap)
}

fn tar_list<'a, R: 'a + Read>(
    it: impl Iterator<Item = std::io::Result<tar::Entry<'a, R>>>,
    first: usize,
    max: usize,
    cap: &Cap,
) -> Result<Listing> {
    let mut entries = Vec::new();
    let mut seen = 0usize;
    for e in it {
        let e = match e {
            Ok(e) => e,
            // A compressed stream cut at the cap ends in a short read: the listing stops there.
            Err(_) if cap.0.get() => {
                return Ok(Listing {
                    entries,
                    first,
                    total: None,
                    cut_short: true,
                });
            }
            Err(e) => return Err(Error::Broken(e.to_string())),
        };
        if seen >= first {
            if entries.len() == max {
                return Ok(Listing {
                    entries,
                    first,
                    total: None,
                    cut_short: false,
                });
            }
            let h = e.header();
            let path = String::from_utf8_lossy(&e.path_bytes())
                .trim_end_matches('/')
                .to_string();
            entries.push(Entry {
                path,
                dir: h.entry_type().is_dir(),
                size: h.size().unwrap_or(0),
                packed: None,
                modified: h.mtime().ok().map(|t| When::Unix(t as i64)),
                encrypted: false,
            });
        }
        seen += 1;
        drop(e);
        if cap.0.get() {
            return Ok(Listing {
                entries,
                first,
                total: None,
                cut_short: true,
            });
        }
    }
    if cap.0.get() {
        return Ok(Listing {
            entries,
            first,
            total: None,
            cut_short: true,
        });
    }
    Ok(Listing {
        entries,
        first,
        total: Some(seen),
        cut_short: false,
    })
}

/// The name a gzip header stores (or the file's own name less `.gz`) and the size its trailer
/// stores (the size mod 4 GiB, as gzip keeps it).
fn gz_one(path: &Path, mut f: std::fs::File) -> Result<Listing> {
    let gz = flate2::read::GzDecoder::new(BufReader::new(f.try_clone()?));
    let header = gz
        .header()
        .ok_or_else(|| Error::Broken("not a gzip file".into()))?;
    let name = header
        .filename()
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .unwrap_or_else(|| {
            let own = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            own.strip_suffix(".gz")
                .or_else(|| own.strip_suffix(".GZ"))
                .unwrap_or(&own)
                .to_string()
        });
    let modified = (header.mtime() != 0).then(|| When::Unix(header.mtime() as i64));
    f.seek(SeekFrom::End(-4))?;
    let mut tail = [0u8; 4];
    f.read_exact(&mut tail)?;
    let packed = f.metadata()?.len();
    Ok(Listing {
        entries: vec![Entry {
            path: name,
            dir: false,
            size: u32::from_le_bytes(tail) as u64,
            packed: Some(packed),
            modified,
            encrypted: false,
        }],
        first: 0,
        total: Some(1),
        cut_short: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testfiles;
    use std::io::Write;

    #[test]
    fn formats_by_name() {
        let f = |n: &str| Format::from_name(Path::new(n));
        assert_eq!(f("a.ZIP"), Some(Format::Zip));
        assert_eq!(f("app.apk"), Some(Format::Zip));
        assert_eq!(f("src.tar.gz"), Some(Format::TarGz));
        assert_eq!(f("src.tgz"), Some(Format::TarGz));
        assert_eq!(f("log.gz"), Some(Format::Gz));
        assert_eq!(f("x.tar"), Some(Format::Tar));
        assert_eq!(f("x.7z"), None);
        assert_eq!(f("gz"), None);
    }

    #[test]
    fn zip_pages() {
        let d = testkit::TempDir::new();
        let p = d.join("a.zip");
        let body = "x".repeat(1000);
        let mut parts = vec![("docs/", ""), ("docs/readme.txt", body.as_str())];
        let names: Vec<String> = (0..20).map(|i| format!("f{i:02}.txt")).collect();
        parts.extend(names.iter().map(|n| (n.as_str(), "hi")));
        testfiles::zip(&p, &parts);
        let l = list(&p, Format::Zip, 0, 5).unwrap();
        assert_eq!(l.total, Some(22));
        assert_eq!(l.entries.len(), 5);
        assert_eq!(l.entries[0].path, "docs");
        assert!(l.entries[0].dir);
        let r = &l.entries[1];
        assert_eq!(
            (r.path.as_str(), r.size, r.dir),
            ("docs/readme.txt", 1000, false)
        );
        assert!(r.packed.unwrap() < 100, "deflated: {:?}", r.packed);
        assert!(matches!(r.modified, Some(When::Local { .. })));
        let tail = list(&p, Format::Zip, 20, 5).unwrap();
        assert_eq!(
            tail.entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            ["f18.txt", "f19.txt"]
        );
        assert!(list(&p, Format::Zip, 99, 5).unwrap().entries.is_empty());
    }

    fn tar_bytes(n: usize) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for i in 0..n {
            let data = vec![b'a'; i * 10];
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mtime(1_700_000_000 + i as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, format!("dir/file{i}.txt"), data.as_slice())
                .unwrap();
        }
        b.into_inner().unwrap()
    }

    #[test]
    fn tar_and_tgz() {
        let d = testkit::TempDir::new();
        let plain = d.join("a.tar");
        std::fs::write(&plain, tar_bytes(12)).unwrap();
        let l = list(&plain, Format::Tar, 2, 3).unwrap();
        assert_eq!(
            l.entries.iter().map(|e| e.size).collect::<Vec<_>>(),
            [20, 30, 40]
        );
        assert_eq!(l.entries[0].path, "dir/file2.txt");
        assert_eq!(l.entries[0].modified, Some(When::Unix(1_700_000_002)));
        assert_eq!(l.total, None);
        assert_eq!(list(&plain, Format::Tar, 0, 100).unwrap().total, Some(12));

        let gz = d.join("a.tar.gz");
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&tar_bytes(12)).unwrap();
        std::fs::write(&gz, enc.finish().unwrap()).unwrap();
        let l = list(&gz, Format::TarGz, 10, 5).unwrap();
        assert_eq!(l.entries.len(), 2);
        assert_eq!(l.total, Some(12));
        assert!(!l.cut_short);

        // Inflating stops at the cap: the entries read so far are kept and the count is unknown.
        let cut = tgz_list(std::fs::File::open(&gz).unwrap(), 0, 100, 3000).unwrap();
        assert!(cut.cut_short);
        assert_eq!(cut.total, None);
        assert!(
            !cut.entries.is_empty() && cut.entries.len() < 12,
            "{}",
            cut.entries.len()
        );
    }

    #[test]
    fn single_gz() {
        let d = testkit::TempDir::new();
        let p = d.join("notes.txt.gz");
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&[b'z'; 5000]).unwrap();
        std::fs::write(&p, enc.finish().unwrap()).unwrap();
        let l = list(&p, Format::Gz, 0, 10).unwrap();
        assert_eq!(l.entries.len(), 1);
        assert_eq!(
            (l.entries[0].path.as_str(), l.entries[0].size),
            ("notes.txt", 5000)
        );
    }

    #[test]
    fn junk_is_an_error() {
        let d = testkit::TempDir::new();
        let p = d.join("bad.zip");
        std::fs::write(&p, b"PK\x03\x04 not really").unwrap();
        assert!(list(&p, Format::Zip, 0, 10).is_err());
        assert!(list(&p, Format::TarGz, 0, 10).is_err());
        assert!(list(&p, Format::Gz, 0, 10).is_err());
    }
}
