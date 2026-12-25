//! Queries on a bare base, without changes on top: what a snapshot answers, for a base that is
//! not in one. A trait rather than methods of `Base`, because the base sits in a layer below
//! the query engine (see scripts/layers.py).

use crate::base::Base;
use crate::error::QueryError;
use crate::rows::{RowHits, RowOptions, RowQuery};

/// Queries on a `Base`. Import it to call them: `use index_core::BaseQuery`.
pub trait BaseQuery {
    /// The entries matching `q`, counted, ordered and cut to the window asked for.
    fn query(&self, q: &RowQuery<'_>, opt: &RowOptions) -> Result<RowHits, QueryError>;

    /// `q` prepared to test entries one at a time (see `RowTest`). Refuses what `query`
    /// refuses.
    fn row_test(&self, q: &RowQuery<'_>) -> Result<crate::rows::RowTest<'_>, QueryError>;

    /// As `Snapshot::folder_set_of`.
    fn folder_set_of(
        &self,
        chains: &[crate::within::Chain<'_>],
        fold: crate::fold::Fold,
        opt: &RowOptions,
    ) -> Result<crate::within::FolderSet, QueryError>;
}

impl BaseQuery for Base {
    fn query(&self, q: &RowQuery<'_>, opt: &RowOptions) -> Result<RowHits, QueryError> {
        crate::rows::run(&self.view(), q, opt)
    }

    fn row_test(&self, q: &RowQuery<'_>) -> Result<crate::rows::RowTest<'_>, QueryError> {
        crate::rows::RowTest::new(self.view(), q)
    }

    fn folder_set_of(
        &self,
        chains: &[crate::within::Chain<'_>],
        fold: crate::fold::Fold,
        opt: &RowOptions,
    ) -> Result<crate::within::FolderSet, QueryError> {
        crate::rows::folder_set(&self.view(), chains, fold, opt)
    }
}
