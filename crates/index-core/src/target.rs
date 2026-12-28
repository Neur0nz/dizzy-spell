//! What a client's changes are made against: the calls the ingest layer makes, so that the same
//! changes can go to a `Writer` over an index held in memory, or to the live layer over a tiny
//! file (`TinyLive`), which hands each to a `Writer` of its own after reading in what it needs.

use crate::writer::{ChangeError, Outcome, Writer};
use crate::{Attrs, FolderId, Found};

/// One child of a folder as a client's listing of the folder found it.
#[derive(Clone, Copy, Debug)]
pub struct ListedChild<'a> {
    pub name: &'a [u8],
    pub is_dir: bool,
    /// Ignored for a folder.
    pub size: u64,
    pub modified: i64,
    /// Only the attributes the index keeps are kept.
    pub extra: Attrs,
}

/// The changes and lookups a client makes. Each means what the `Writer` method of the same name
/// means; `Writer` is the definition.
pub trait Target {
    fn find(&self, parent: FolderId, name: &[u8]) -> Option<Found>;
    fn put_folder_with(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
        extra: &Attrs,
    ) -> Result<FolderId, ChangeError>;
    fn put_folder(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
    ) -> Result<FolderId, ChangeError> {
        self.put_folder_with(parent, name, modified, &Attrs::default())
    }
    fn sync_children(
        &mut self,
        parent: FolderId,
        listing: &[ListedChild<'_>],
    ) -> Vec<Option<FolderId>>;
    fn remove(&mut self, parent: FolderId, name: &[u8]) -> Outcome;
    fn set_listed(&mut self, folder: FolderId, time: Option<i64>);
    fn listed(&self, folder: FolderId) -> Option<i64>;
    fn set_full_listing(&mut self, full: Option<crate::FullListing>);
    fn full_listing(&self) -> Option<crate::FullListing>;
    /// See `Writer::restart_full_listing`. False, with nothing done, for an index that keeps no
    /// full listing.
    fn restart_full_listing(&mut self, full: crate::FullListing) -> bool;
    /// See `Writer::forget_listed_under`. Nothing for an index that keeps no full listing: no
    /// folder is skipped by its times.
    fn forget_listed_under(&mut self, top: FolderId);
    /// See `Writer::publish_listed`.
    fn publish_listed(&mut self);
    fn folder_epoch(&self) -> u64;
    fn is_folder_at(&self, folder: FolderId, parent: FolderId, name: &[u8]) -> bool;
    fn set_mark(&mut self, mark: &[u8]) -> Outcome;
}

/// A change to apply on the thread that owns the target.
pub type Change = Box<dyn FnOnce(&mut dyn Target) + Send>;

impl Target for Writer {
    fn find(&self, parent: FolderId, name: &[u8]) -> Option<Found> {
        Writer::find(self, parent, name)
    }
    fn put_folder_with(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
        extra: &Attrs,
    ) -> Result<FolderId, ChangeError> {
        Writer::put_folder_with(self, parent, name, modified, extra)
    }
    fn sync_children(
        &mut self,
        parent: FolderId,
        listing: &[ListedChild<'_>],
    ) -> Vec<Option<FolderId>> {
        Writer::sync_children(self, parent, listing)
    }
    fn remove(&mut self, parent: FolderId, name: &[u8]) -> Outcome {
        Writer::remove(self, parent, name)
    }
    fn set_listed(&mut self, folder: FolderId, time: Option<i64>) {
        Writer::set_listed(self, folder, time)
    }
    fn listed(&self, folder: FolderId) -> Option<i64> {
        Writer::listed(self, folder)
    }
    fn set_full_listing(&mut self, full: Option<crate::FullListing>) {
        Writer::set_full_listing(self, full)
    }
    fn full_listing(&self) -> Option<crate::FullListing> {
        Writer::full_listing(self)
    }
    fn restart_full_listing(&mut self, full: crate::FullListing) -> bool {
        Writer::restart_full_listing(self, full);
        true
    }
    fn forget_listed_under(&mut self, top: FolderId) {
        Writer::forget_listed_under(self, top)
    }
    fn publish_listed(&mut self) {
        Writer::publish_listed(self)
    }
    fn folder_epoch(&self) -> u64 {
        Writer::folder_epoch(self)
    }
    fn is_folder_at(&self, folder: FolderId, parent: FolderId, name: &[u8]) -> bool {
        Writer::is_folder_at(self, folder, parent, name)
    }
    fn set_mark(&mut self, mark: &[u8]) -> Outcome {
        Writer::set_mark(self, mark)
    }
}
