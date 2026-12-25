//! A system whose processes this app does not read.

use super::{Id, No, Snapshot};
use std::io;
use std::path::Path;

#[derive(Default)]
pub struct Reader;

impl Reader {
    pub fn read(&mut self) -> io::Result<Snapshot> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub fn close(_: Id) -> Result<(), No> {
    Err(No::NotAllowed)
}

pub fn kill(_: Id) -> Result<(), No> {
    Err(No::NotAllowed)
}

pub fn holders(_: &Path) -> io::Result<Vec<Id>> {
    Err(io::ErrorKind::Unsupported.into())
}
