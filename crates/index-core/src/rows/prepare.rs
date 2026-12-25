//! Checking a query and looking its conditions up in a view.

use super::filter::Filter;
use super::names::{More, NameTest};
use super::query::{check_ext, QueryWatch, RowQuery};
use crate::base::ROOT;
use crate::error::QueryError;
use crate::needle::Needle;
use crate::search::Options;
use crate::tree::FolderId;
use crate::view::View;

/// A query with every field checked and its conditions looked up in a view. Whatever answers
/// a query starts here, so that all refuse the same ones, with the same error.
pub(super) struct Prepared<'q> {
    pub(super) needle: Option<Needle>,
    /// The extension ID asked for; `Some(None)` when no name has that extension.
    pub(super) ext: Option<Option<u32>>,
    pub(super) more: Option<More<'q>>,
    /// Never the root, which is no scope.
    pub(super) scope: Option<FolderId>,
    pub(super) filter: Filter,
    watch: Option<&'q QueryWatch>,
}

impl<'q> Prepared<'q> {
    pub(super) fn new(view: &View<'_>, q: &RowQuery<'q>) -> Result<Prepared<'q>, QueryError> {
        let dict = view.base.names.dictionary();
        let needle = q
            .text
            .map(|text| Needle::with_fold(text, dict, q.fold))
            .transpose()?;
        let ext = q
            .ext
            .map(|e| check_ext(e).map(|()| view.find_ext(e)))
            .transpose()?;
        let more = More::new(view, q)?;
        q.check_attrs(view.base.attrs())?;
        if q.scope.is_some_and(|f| view.tree.dir.get(f).is_none()) {
            return Err(QueryError::UnknownScope);
        }
        Ok(Prepared {
            needle,
            ext,
            more,
            scope: q.scope.filter(|&f| f != ROOT),
            filter: Filter {
                kind: q.kind,
                ranges: q.ranges(),
                flags: q.flag_test(),
            },
            watch: q.watch,
        })
    }

    /// Whether a condition holds for no entry: an extension no name has, an empty set or an
    /// empty range.
    pub(super) fn impossible(&self) -> bool {
        self.ext == Some(None)
            || self.more.as_ref().is_some_and(More::empty)
            || self.filter.ranges.iter().flatten().any(|(lo, hi)| lo > hi)
    }

    /// The name conditions.
    pub(super) fn test<'t>(&'t self, view: &View<'t>, opt: &'t Options) -> NameTest<'t> {
        NameTest {
            view: *view,
            needle: self.needle.as_ref(),
            ext: self.ext.flatten(),
            more: self.more.as_ref(),
            opt,
            watch: self.watch,
        }
    }
}
