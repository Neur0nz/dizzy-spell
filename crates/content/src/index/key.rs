//! The key the index is sealed under, in a file beside it. On Windows DPAPI seals the file, so that
//! only this user on this machine can open it. Elsewhere it holds the key itself, and only its
//! owner may read it.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

use crate::seal::invalid;

const MAGIC: &[u8] = b"DZKEY1";

/// The key saved in `file`. If there is none, or one that will not open, a new one is made and
/// saved: the old one is for another user or machine, or its master key is gone, and it will not
/// open later either. What it sealed is dropped and read again.
pub(super) fn load_or_create(file: &Path) -> io::Result<[u8; 32]> {
    let saved = std::fs::read(file).and_then(|b| {
        let sealed = b.strip_prefix(MAGIC).ok_or_else(|| invalid("not a key"))?;
        let key = open(sealed).map_err(|_| invalid("not this user's key"))?;
        key.try_into().map_err(|_| invalid("not a key"))
    });
    match saved {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) => {}
        read => return read,
    }
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(io::Error::other)?;
    let bytes = [MAGIC, &seal(&key)?].concat();
    // Whole or not there, and never readable by others.
    let aside = file.with_extension("new");
    let _ = std::fs::remove_file(&aside);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(&aside)?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&aside, file)?;
    Ok(key)
}

#[cfg(windows)]
use crate::sys::{protect as seal, unprotect as open};

#[cfg(not(windows))]
fn seal(key: &[u8]) -> io::Result<Vec<u8>> {
    Ok(key.to_vec())
}

#[cfg(not(windows))]
fn open(sealed: &[u8]) -> io::Result<Vec<u8>> {
    Ok(sealed.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_stays_the_same_until_its_file_is_damaged() {
        let dir = testkit::TempDir::new();
        let file = dir.join("key");
        let key = load_or_create(&file).unwrap();
        assert_eq!(load_or_create(&file).unwrap(), key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        #[cfg(windows)]
        assert!(memchr::memmem::find(&std::fs::read(&file).unwrap(), &key).is_none());
        for bad in [&b""[..], b"DZKEY1", b"something else"] {
            std::fs::write(&file, bad).unwrap();
            let new = load_or_create(&file).unwrap();
            assert_ne!(new, key);
            assert_eq!(load_or_create(&file).unwrap(), new);
        }
    }
}
