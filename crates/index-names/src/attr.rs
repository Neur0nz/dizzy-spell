//! The attributes of an entry besides its name and place: the columns rows can be filtered by
//! range and sorted by.

/// Modified times are stored with the sign bit flipped, which keeps their order as unsigned
/// numbers.
#[inline]
pub fn bias(t: i64) -> u64 {
    (t as u64) ^ (1 << 63)
}

#[inline]
pub fn unbias(v: u64) -> i64 {
    (v ^ (1 << 63)) as i64
}

/// An attribute kept for every entry as a column of numbers. Times are kept biased (see
/// `bias`), so every attribute compares as an unsigned number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Attr {
    /// Size in bytes. A folder's is 0.
    Size,
    /// Modified time.
    Modified,
    /// Creation time, when the index keeps `AttrSet::CREATED`.
    Created,
    /// Last access time, when the index keeps `AttrSet::ACCESSED`.
    Accessed,
    /// The owner's user ID, when the index keeps `AttrSet::OWNER`.
    Owner,
}

impl Attr {
    /// How many attributes there are.
    pub const COUNT: usize = 5;
    /// Every attribute, each at its `index`.
    pub const ALL: [Attr; Attr::COUNT] = [
        Attr::Size,
        Attr::Modified,
        Attr::Created,
        Attr::Accessed,
        Attr::Owner,
    ];

    /// The attribute's place in `ALL`, and in any array kept per attribute.
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The optional attributes kept in columns of their own, at their `optional` places.
    pub const OPTIONAL: [Attr; OPTIONAL] = [Attr::Created, Attr::Accessed, Attr::Owner];

    /// The attribute's place among the optional columns (see `Optional`); `None` for size and
    /// modified time, which every index keeps.
    #[inline]
    pub const fn optional(self) -> Option<usize> {
        match self {
            Attr::Size | Attr::Modified => None,
            Attr::Created => Some(0),
            Attr::Accessed => Some(1),
            Attr::Owner => Some(2),
        }
    }

    /// The optional attribute an index must keep to have this one; empty for size and
    /// modified time, which every index keeps.
    pub const fn needs(self) -> AttrSet {
        match self {
            Attr::Size | Attr::Modified => AttrSet::EMPTY,
            Attr::Created => AttrSet::CREATED,
            Attr::Accessed => AttrSet::ACCESSED,
            Attr::Owner => AttrSet::OWNER,
        }
    }
}

/// The optional attributes an index keeps, beyond name, size and modified time. Off by default;
/// an attribute that is off costs nothing per entry. The set is fixed for the life of an index:
/// changing it means building the index again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AttrSet(u8);

impl AttrSet {
    /// No optional attributes: the index as it was before they existed.
    pub const EMPTY: AttrSet = AttrSet(0);
    /// Creation time (birth time). Not every file system has one.
    pub const CREATED: AttrSet = AttrSet(1);
    /// Last access time, as of the last walk or change: reads are not followed.
    pub const ACCESSED: AttrSet = AttrSet(2);
    /// The owner's user ID.
    pub const OWNER: AttrSet = AttrSet(4);
    /// Hidden, read-only and system, kept in the flags every entry has already.
    pub const FLAGS: AttrSet = AttrSet(8);
    /// Whether a file is online only, kept in the flags too: a cloud service's file whose
    /// contents are not on this disk. Not searched by, only counted (`Snapshot::online_space`).
    pub const ONLINE: AttrSet = AttrSet(16);
    const ALL_BITS: u8 = 0b1_1111;

    /// The set as one byte, for saving. Only the low five bits are ever set.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// The set saved as `bits`; `None` when a bit no attribute uses is set.
    pub const fn from_bits(bits: u8) -> Option<AttrSet> {
        if bits & !AttrSet::ALL_BITS == 0 {
            Some(AttrSet(bits))
        } else {
            None
        }
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every attribute in `other` is in this set.
    pub const fn contains(self, other: AttrSet) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: AttrSet) -> AttrSet {
        AttrSet(self.0 | other.0)
    }

    /// The attributes of this set that are not in `other`.
    pub const fn without(self, other: AttrSet) -> AttrSet {
        AttrSet(self.0 & !other.0)
    }

    /// The first attribute of the set alone, in the order of the constants above; empty for
    /// the empty set.
    pub const fn first(self) -> AttrSet {
        AttrSet(self.0 & self.0.wrapping_neg())
    }

    /// The bits of an entry's flags this set lets an index keep besides `FLAG_DIR`: the
    /// hidden, read-only and system bits with `FLAGS`, `Attrs::ONLINE` with `ONLINE`.
    pub const fn flag_bits(self) -> u8 {
        let mut bits = 0;
        if self.contains(AttrSet::FLAGS) {
            bits |= Attrs::FLAG_BITS;
        }
        if self.contains(AttrSet::ONLINE) {
            bits |= Attrs::ONLINE;
        }
        bits
    }

    /// Whether any of these is kept in a column of its own (`Attr::OPTIONAL`), not in the flags.
    pub const fn has_columns(self) -> bool {
        !self
            .without(AttrSet::FLAGS)
            .without(AttrSet::ONLINE)
            .is_empty()
    }

    /// One value per optional column: `make()` for each attribute this set keeps, `None` for
    /// the others.
    pub fn columns<T>(self, mut make: impl FnMut() -> T) -> Optional<T> {
        Attr::OPTIONAL.map(|a| self.contains(a.needs()).then(&mut make))
    }

    /// This set with `other` added when `on`.
    pub const fn with(self, other: AttrSet, on: bool) -> AttrSet {
        if on {
            self.union(other)
        } else {
            self
        }
    }
}

/// The values of the optional attributes for one entry, on their way into the index. Values of
/// attributes not in the index's `AttrSet` are left at their defaults and never kept. The
/// default is "unknown" for every value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attrs {
    /// Unix seconds; `UNKNOWN_TIME` where the file system keeps no creation time.
    pub created: i64,
    /// Unix seconds; `UNKNOWN_TIME` when not read.
    pub accessed: i64,
    /// The owner's user ID; `UNKNOWN_OWNER` when not read.
    pub owner: u32,
    /// `HIDDEN`, `READONLY`, `SYSTEM` and `ONLINE`, in the bits they have in an entry's flags.
    pub flags: u8,
}

impl Attrs {
    /// A time that is not known. It sorts before every known time.
    pub const UNKNOWN_TIME: i64 = i64::MIN;
    pub const UNKNOWN_OWNER: u32 = u32::MAX;
    pub const HIDDEN: u8 = 2;
    pub const READONLY: u8 = 4;
    pub const SYSTEM: u8 = 8;
    /// `HIDDEN | READONLY | SYSTEM`: those a search can ask for.
    pub const FLAG_BITS: u8 = Attrs::HIDDEN | Attrs::READONLY | Attrs::SYSTEM;
    /// A file whose contents are online only (`AttrSet::ONLINE`).
    pub const ONLINE: u8 = 16;

    /// These values as an index keeping `set` holds them: the values of the attributes it does
    /// not keep are unknown, and the flags it does not keep are dropped.
    pub fn kept(self, set: AttrSet) -> Attrs {
        let unknown = Attrs::default();
        let keep = |a: AttrSet| set.contains(a);
        Attrs {
            created: if keep(AttrSet::CREATED) {
                self.created
            } else {
                unknown.created
            },
            accessed: if keep(AttrSet::ACCESSED) {
                self.accessed
            } else {
                unknown.accessed
            },
            owner: if keep(AttrSet::OWNER) {
                self.owner
            } else {
                unknown.owner
            },
            flags: self.flags & set.flag_bits(),
        }
    }

    /// The value of an optional attribute in the stored form: times biased (see `bias`), the
    /// owner as is.
    #[inline]
    pub fn stored(&self, attr: Attr) -> u64 {
        match attr {
            Attr::Created => bias(self.created),
            Attr::Accessed => bias(self.accessed),
            Attr::Owner => self.owner as u64,
            Attr::Size | Attr::Modified => unreachable!("{attr:?} is not an optional attribute"),
        }
    }

    /// Set an optional attribute from its stored form, as `stored` gives it.
    #[inline]
    pub(crate) fn set_stored(&mut self, attr: Attr, v: u64) {
        match attr {
            Attr::Created => self.created = unbias(v),
            Attr::Accessed => self.accessed = unbias(v),
            // A stored owner is at most `u32::MAX`; validation checks it.
            Attr::Owner => self.owner = v as u32,
            Attr::Size | Attr::Modified => unreachable!("{attr:?} is not an optional attribute"),
        }
    }

    /// The values of a row: its flags byte and, for each optional column the row's container
    /// has, its value there.
    #[inline]
    pub fn of_row(flags: u8, value: impl Fn(usize) -> Option<u64>) -> Attrs {
        let mut a = Attrs {
            flags: flags & (Attrs::FLAG_BITS | Attrs::ONLINE),
            ..Attrs::default()
        };
        for (k, attr) in Attr::OPTIONAL.into_iter().enumerate() {
            if let Some(v) = value(k) {
                a.set_stored(attr, v);
            }
        }
        a
    }
}

impl Default for Attrs {
    fn default() -> Attrs {
        Attrs {
            created: Attrs::UNKNOWN_TIME,
            accessed: Attrs::UNKNOWN_TIME,
            owner: Attrs::UNKNOWN_OWNER,
            flags: 0,
        }
    }
}

/// How many attributes have optional columns.
pub const OPTIONAL: usize = 3;

/// One value per optional column, at `Attr::optional`: `None` where the index does not keep
/// the attribute.
pub type Optional<T> = [Option<T>; OPTIONAL];

/// A range per attribute in the stored form, both ends included; `None` where an attribute is
/// not tested.
pub type Ranges = [Option<(u64, u64)>; Attr::COUNT];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_attribute_is_at_its_index() {
        for (i, a) in Attr::ALL.into_iter().enumerate() {
            assert_eq!(a.index(), i);
        }
    }

    #[test]
    fn sets_save_as_their_bits() {
        let all = AttrSet::CREATED
            .union(AttrSet::ACCESSED)
            .union(AttrSet::OWNER)
            .union(AttrSet::FLAGS)
            .union(AttrSet::ONLINE);
        assert_eq!(all.bits(), 0b1_1111);
        for b in 0..=u8::MAX {
            match AttrSet::from_bits(b) {
                Some(s) => assert_eq!(s.bits(), b),
                None => assert!(b > 0b1_1111),
            }
        }
        assert!(AttrSet::EMPTY.is_empty() && AttrSet::default().is_empty());
        assert!(all.contains(AttrSet::OWNER) && !AttrSet::FLAGS.contains(AttrSet::OWNER));
        assert_eq!(AttrSet::EMPTY.with(AttrSet::FLAGS, true), AttrSet::FLAGS);
        assert_eq!(AttrSet::FLAGS.with(AttrSet::OWNER, false), AttrSet::FLAGS);
        assert_eq!(all.without(AttrSet::OWNER).bits(), 0b1_1011);
        assert_eq!(all.first(), AttrSet::CREATED);
        assert_eq!(AttrSet::FLAGS.union(AttrSet::OWNER).first(), AttrSet::OWNER);
        assert_eq!(AttrSet::EMPTY.first(), AttrSet::EMPTY);
    }

    #[test]
    fn flags_and_columns_are_told_apart() {
        let flags = AttrSet::FLAGS.union(AttrSet::ONLINE);
        assert!(!flags.has_columns() && !AttrSet::EMPTY.has_columns());
        assert!(flags.union(AttrSet::OWNER).has_columns());
        for a in Attr::ALL {
            assert_eq!(a.needs().has_columns(), a.optional().is_some());
        }
        // What an index does not keep is dropped, each kind of flag for itself.
        let all = Attrs {
            flags: Attrs::FLAG_BITS | Attrs::ONLINE,
            ..Attrs::default()
        };
        assert_eq!(all.kept(AttrSet::ONLINE).flags, Attrs::ONLINE);
        assert_eq!(all.kept(AttrSet::FLAGS).flags, Attrs::FLAG_BITS);
        assert_eq!(all.kept(flags), all);
        assert_eq!(Attrs::of_row(all.flags | 1, |_| None), all);
    }

    #[test]
    fn size_and_modified_need_nothing() {
        for a in Attr::ALL {
            let optional = !matches!(a, Attr::Size | Attr::Modified);
            assert_eq!(a.needs().is_empty(), !optional, "{a:?}");
        }
    }
}
