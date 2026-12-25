//! Every file of an NTFS volume, read from its master file table (`$MFT`).
//!
//! NTFS keeps a record of about 1 KiB for each file and folder in one table: its names, each
//! with the folder it is in, its size, times and attributes. Reading that table from one end to
//! the other takes one long sequential read where a walk opens every folder. It takes
//! administrator rights, since it reads the volume itself and not through its files.
//!
//! - `disk` finds the table on the volume, and which of its records are in use.
//! - `record` reads one record. It takes bytes and gives values, so it is tested on any system.
//! - `scan` reads the whole table on several threads, and groups what it found by folder
//!   (`Volume`).
//! - `wire` is what goes from the process with the rights to the one without: the listings of
//!   the folders asked for (`Volume::send`), held compactly (`Table`) until each is taken. The
//!   one with the rights can also be asked to lengthen volumes' change journals (`Lengthen`).
//!
//! What comes out is what listing each folder would give, with these rules:
//! - Only the long names: an 8.3 alias is no file of its own. A file with several names (hard
//!   links) is an entry in each folder that names it.
//! - The table's own files (`$MFT`, `$Extend` and what is in it) are left out, as NTFS leaves
//!   them out of listings.
//! - A folder that a listing might show otherwise is not sent, and an entry whose metadata a
//!   listing might show otherwise says so (`Entry::ask`): files of a cloud service, whose
//!   state its driver adds to the listing, and two files of one name, which a table read while
//!   files are replaced can hold. Where so many entries are to be asked about that listing the
//!   folder is quicker, it is not sent either.
//! - Asked for what files take on the disk instead (`Want::Space`), it says that of every file,
//!   whatever its driver, and which of them have several names. Of a folder that the caller may
//!   not list it says how much is in it.
//! - A record that was being written as it was read is read again, and the read fails as a
//!   whole if it stays unreadable: nothing is left out silently.

#![forbid(unsafe_code)]

mod disk;
mod record;
mod scan;
#[cfg(test)]
mod testing;
mod wire;

pub use disk::{Buffer, ReadAt, PAGE};
pub use scan::{scan, Error, Progress, ScanOptions, Volume};
#[doc(hidden)]
pub use wire::chunk_of;
pub use wire::{
    read_reply, read_request, write_lengthen, write_reply, write_request, Ask, Asked, Entry,
    Folder, Lengthen, Name, Reply, Request, Table, Want, Within, VERSION,
};

/// The record of a volume's root folder.
pub const ROOT: u64 = 5;
