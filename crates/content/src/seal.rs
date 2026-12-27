//! Blocks of bytes compressed with zstd and sealed with AES-256-GCM, for the files this crate
//! keeps on disk. One that was changed, cut short or moved fails its check and is not read.

use std::cell::RefCell;
use std::fs::File;
use std::io;

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use zstd::bulk::{Compressor, Decompressor};

const TAG: usize = 16;

/// Seals and opens blocks under one key.
pub(crate) struct Seal(Aes256Gcm);

/// Which block it is: no two under one key may have the same number.
#[derive(Clone, Copy)]
pub(crate) struct Number {
    pub file: u64,
    pub block: u32,
}

impl Number {
    fn nonce(self) -> Nonce<aes_gcm::aead::consts::U12> {
        let mut n = Nonce::default();
        n[..4].copy_from_slice(&self.block.to_le_bytes());
        n[4..].copy_from_slice(&self.file.to_le_bytes());
        n
    }
}

/// What a thread that seals or opens blocks keeps from one to the next.
#[derive(Default)]
struct Scratch {
    packed: Vec<u8>,
    /// With its level.
    compressor: Option<(i32, Compressor<'static>)>,
    decompressor: Option<Decompressor<'static>>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::default();
}

impl Seal {
    pub fn new(key: &[u8; 32]) -> Seal {
        Seal(Aes256Gcm::new_from_slice(key).expect("32-byte key"))
    }

    /// Gives `plain`, compressed at `level` and sealed, to `write`.
    pub fn seal<T>(
        &self,
        number: Number,
        plain: &[u8],
        level: i32,
        write: impl FnOnce(&[u8]) -> io::Result<T>,
    ) -> io::Result<T> {
        SCRATCH.with_borrow_mut(|s| {
            let compressor = match &mut s.compressor {
                Some((l, c)) if *l == level => c,
                other => &mut other.insert((level, Compressor::new(level)?)).1,
            };
            s.packed.clear();
            s.packed
                .reserve(zstd::zstd_safe::compress_bound(plain.len()) + TAG);
            compressor.compress_to_buffer(plain, &mut s.packed)?;
            let tag = self
                .0
                .encrypt_inout_detached(&number.nonce(), b"", s.packed.as_mut_slice().into())
                .map_err(|_| io::Error::other("encryption failed"))?;
            s.packed.extend_from_slice(&tag);
            write(&s.packed)
        })
    }

    /// The `size` bytes sealed as `number` in the `len` bytes of `file` at `offset`, in `plain`.
    pub fn open(
        &self,
        number: Number,
        file: &File,
        offset: u64,
        len: u32,
        size: u32,
        plain: &mut Vec<u8>,
    ) -> io::Result<()> {
        SCRATCH.with_borrow_mut(|s| {
            s.packed.resize(len as usize, 0);
            if crate::file::read_at(file, &mut s.packed, offset)? < s.packed.len() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let Some(end) = s.packed.len().checked_sub(TAG) else {
                return Err(invalid("block too short"));
            };
            let (packed, tag) = s.packed.split_at_mut(end);
            let tag = Tag::try_from(&*tag).expect("16 bytes");
            self.0
                .decrypt_inout_detached(&number.nonce(), b"", (&mut *packed).into(), &tag)
                .map_err(|_| invalid("block fails its check"))?;
            let decompressor = match &mut s.decompressor {
                Some(d) => d,
                none => none.insert(Decompressor::new()?),
            };
            plain.clear();
            plain.reserve_exact(size as usize);
            match decompressor.decompress_to_buffer(&*packed, plain) {
                Ok(n) if n == size as usize => Ok(()),
                _ => Err(invalid("block of another size")),
            }
        })
    }
}

#[cfg(unix)]
pub(crate) fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

#[cfg(windows)]
pub(crate) fn write_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(file, bytes, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
        offset += n as u64;
    }
    Ok(())
}

pub(crate) fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}
