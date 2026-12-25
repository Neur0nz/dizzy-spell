//! Testing single entries against a query.

use super::filter::{in_ranges, Filter};
use super::names::More;
use super::prepare::Prepared;
use super::query::RowQuery;
use crate::attr::{bias, Attr};
use crate::base::ROOT;
use crate::error::QueryError;
use crate::needle::Needle;
use crate::tree::{FolderId, NONE};
use crate::view::{Hit, View};
use crate::within::FolderSet;

/// A query prepared to test entries one at a time: what `RowTest::holds` answers for a hit is
/// whether `query` would return that hit. For a client that already has a few entries in hand
/// (the ones a user opened before, say) and needs to know which of them a query keeps, without
/// running the query. The order and the window of the query are ignored.
pub struct RowTest<'a> {
    view: View<'a>,
    needle: Option<Needle>,
    /// The extension ID asked for; `Some(None)` when no name has that extension.
    ext: Option<Option<u32>>,
    more: Option<More<'static>>,
    /// Never the root, which is no scope.
    scope: Option<FolderId>,
    /// A copy of the query's folder set, which shares its bits.
    within: Option<FolderSet>,
    filter: Filter,
}

impl<'a> RowTest<'a> {
    /// Prepare `q`, refusing exactly the queries `run` refuses.
    pub(crate) fn new(view: View<'a>, q: &RowQuery<'_>) -> Result<RowTest<'a>, QueryError> {
        let Prepared {
            needle,
            ext,
            more,
            scope,
            filter,
            ..
        } = Prepared::new(&view, q)?;
        Ok(RowTest {
            view,
            needle,
            ext,
            more: more.map(More::into_owned),
            scope,
            within: q.within.cloned(),
            filter,
        })
    }

    /// Whether the query returns the entry `hit` names. False for a hit that names no living
    /// entry here.
    pub fn holds(&self, hit: Hit) -> bool {
        let Some(e) = self.view.entry(hit) else {
            return false;
        };
        let f = &self.filter;
        if !f.kind_passes(e.is_dir) || !f.flags_pass(e.extra.flags) {
            return false;
        }
        let in_range = in_ranges(&f.ranges, |attr| match attr {
            Attr::Size => e.size,
            Attr::Modified => bias(e.modified),
            other => e.extra.stored(other),
        });
        if !in_range {
            return false;
        }
        let (id, _) = self.view.row(hit.row());
        let name_ok = match self.ext {
            Some(None) => false,
            Some(Some(x)) => self.view.ext_of(id) == x,
            None => true,
        } && self.needle.as_ref().is_none_or(|nd| nd.matches(&e.name))
            && self.more.as_ref().is_none_or(|m| m.holds(&self.view, id));
        if !name_ok {
            return false;
        }
        if self
            .within
            .as_ref()
            .is_some_and(|set| !set.admits(e.parent, &e.name))
        {
            return false;
        }
        let Some(scope) = self.scope else {
            return true;
        };
        let dir = &self.view.tree.dir;
        let mut folder = e.parent;
        while folder != ROOT {
            if folder == scope {
                return true;
            }
            match dir.get(folder) {
                Some(d) if d.parent != NONE => folder = d.parent,
                _ => return false,
            }
        }
        false
    }
}
