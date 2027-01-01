//! What the person chose to leave out of the index, and how it is saved.
//!
//! The walker and the watcher both apply these through `list::Rules`, so a folder listed again
//! by the watcher leaves out exactly what the first walk left out. A listing is applied as
//! "this folder holds exactly this", so after the settings change, walking again and sending
//! the walk removes what is now skipped and adds what no longer is.

use index_core::AttrSet;
use std::io;
use std::path::{Path, PathBuf};

/// The indexing settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexSettings {
    /// Names, or globs with `*` and `?`, matched against one file or folder name. A match
    /// leaves out that entry and, for a folder, everything below it. Case-insensitive (ASCII)
    /// on Windows and macOS. The roots themselves are never matched.
    pub skip_names: Vec<String>,
    /// What is indexed: folders marked Index or Leave out. An entry is indexed when the
    /// nearest place at or above it says Index (`places`). Network shares are left out until
    /// a place at or below one says Index.
    pub places: Vec<Place>,
    /// Leave out what the system keeps for itself: pseudo file systems such as `/proc` and
    /// `/sys` (listed, not gone into), Windows files marked both hidden and system,
    /// `SYSTEM_NAMES`, and the snapshots and caches of network storage (`is_share_copy`).
    pub skip_system: bool,
    /// Leave out hidden entries: names starting with `.` (and, on Windows, the hidden
    /// attribute), with everything below them.
    pub skip_hidden: bool,
    /// A folder that cannot be listed (no permission) has nothing below it in the index,
    /// whatever this says: without admin rights nothing can list it. This decides whether the
    /// folder itself is shown. Hiding costs one extra open per folder while walking.
    pub show_unreadable: bool,
    /// Extra attributes to index. Changing them builds the index again, walking everything.
    pub attributes: Attributes,
    /// How often, in hours, to walk network shares again, as a backstop for the changes
    /// their change notification misses; 0 never. It changes no walk, so changing it alone
    /// walks nothing again (`same_walk`).
    pub share_rescan_hours: u32,
    /// How walks behind a searchable index treat the rest of the PC. Changing these changes
    /// no entry: see `same_walk`.
    pub background: Background,
    /// List Windows shares with Dizzy's own SMB client, which takes one round trip a folder
    /// where Windows' takes three or four. Off: Windows' own client lists them, as Explorer
    /// does, for a network whose security tools flag any program but Windows that talks to
    /// file servers itself. It finds the same entries either way, so changing it walks
    /// nothing again (`same_walk`). Only Windows has it; elsewhere the system's client lists
    /// shares.
    pub own_smb_client: bool,
    /// Read local NTFS drives' own tables of their files when the person has the index rebuilt,
    /// adds a whole drive or has one measured, with administrator rights that Windows asks them
    /// for each time (`admin`). A walk finds the same entries as by listing every folder, so
    /// changing it walks nothing again (`same_walk`). Only Windows has it.
    pub admin_access: bool,
    /// Share what is found on network shares with the person's other computers that index them,
    /// and use what those found (`shared`). Off unless asked for: whoever may read the share can
    /// then read the names of all that this person may see on it. A walk finds the same entries
    /// either way, so changing it walks nothing again (`same_walk`).
    pub share_listings: bool,
    /// Read from a file written before places (no `places = listed` line): its places are only
    /// the folders it skipped, and what it walked was the home folder, which the engine adds
    /// once (`places::upgraded`) and saves. Never written; false for settings made in code.
    pub before_places: bool,
}

/// A folder (or file) and whether it and what is below it are indexed, up to a nearer place.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Place {
    pub path: PathBuf,
    /// Index (true) or Leave out (false).
    pub index: bool,
}

impl Place {
    pub fn index(path: impl Into<PathBuf>) -> Place {
        Place {
            path: path.into(),
            index: true,
        }
    }

    pub fn leave_out(path: impl Into<PathBuf>) -> Place {
        Place {
            path: path.into(),
            index: false,
        }
    }
}

/// Walk etiquette for walks that run while the index answers searches: catching up after a
/// restart, walking again for new settings, folders that appeared. A first index has nothing
/// to search until it is done, so it always walks at full speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Background {
    /// Walk at below-normal CPU and I/O priority, and with one thread on a hard drive, so
    /// that the walk waits rather than the person. On an idle PC it costs nothing.
    pub low_priority: bool,
    /// After a restart, catch up on folders on a hard drive only once the PC has been idle
    /// for a minute; the saved index answers meanwhile.
    pub wait_for_idle: bool,
}

impl Default for Background {
    fn default() -> Background {
        Background {
            low_priority: true,
            wait_for_idle: true,
        }
    }
}

/// Attributes beyond name, size and modified time: `created` is on by default, the others off.
/// A saved file says each one, so a new default only reaches a new install. One that is off costs
/// nothing; one that is on is read with the metadata the walk reads anyway, so it costs no
/// extra call per entry.
///
/// What the values mean:
/// - `created` is the birth time where the file system keeps one (statx on Linux, macOS,
///   Windows) and unknown where it does not. The change time (ctime) is never used for it.
/// - `accessed` is as of the last walk or change: reads are not followed, and most Linux
///   systems update it at most once a day (relatime).
/// - `flags`: on Windows the hidden, read-only and system attributes. Elsewhere hidden means
///   the name starts with `.` (or, on macOS, the hidden flag is set), read-only means no write
///   permission for anyone, and nothing is system.
/// - `owner` is the owner's user ID on Unix. It is not indexed on Windows: reading it there
///   costs a security query per entry, which would double the walk. Turning it on there keeps
///   the choice in the settings (they stay the same on every platform) and applies the rest:
///   `set` leaves owner out, so the index and its save are as without it, and `not_indexed`
///   says why, which the engine reports through `Engine::settings_error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    pub created: bool,
    pub accessed: bool,
    /// Hidden, read-only and system flags.
    pub flags: bool,
    pub owner: bool,
}

impl Default for Attributes {
    fn default() -> Attributes {
        Attributes {
            created: true,
            ..Attributes::NONE
        }
    }
}

impl Attributes {
    /// None of them.
    pub const NONE: Attributes = Attributes {
        created: false,
        accessed: false,
        flags: false,
        owner: false,
    };

    /// Whether `owner` is indexed on this platform. Where it is not, turning it on is kept in
    /// the settings, changes nothing, and `not_indexed` says so.
    pub const OWNER_INDEXED: bool = !cfg!(windows);

    /// Whether the index tells the files that are online only, whatever the settings: only
    /// Windows says which those are.
    const ONLINE_INDEXED: bool = cfg!(windows);

    /// The attributes the index keeps: those turned on that this platform indexes, and what is
    /// online only where it can be told.
    pub fn set(&self) -> AttrSet {
        self.set_where(Attributes::OWNER_INDEXED)
            .with(AttrSet::ONLINE, Attributes::ONLINE_INDEXED)
    }

    /// Why an attribute turned on is not indexed on this platform, for the person to see;
    /// `None` when every one turned on is.
    pub fn not_indexed(&self) -> Option<String> {
        self.not_indexed_where(Attributes::OWNER_INDEXED)
    }

    fn set_where(&self, owner_indexed: bool) -> AttrSet {
        AttrSet::EMPTY
            .with(AttrSet::CREATED, self.created)
            .with(AttrSet::ACCESSED, self.accessed)
            .with(AttrSet::FLAGS, self.flags)
            .with(AttrSet::OWNER, self.owner && owner_indexed)
    }

    fn not_indexed_where(&self, owner_indexed: bool) -> Option<String> {
        (self.owner && !owner_indexed).then(|| {
            "the owner is not indexed on Windows (reading it would take a security query per \
             entry); the other settings are in use"
                .to_string()
        })
    }
}

/// Names skipped by default: version-control internals and caches that are large, change
/// often and are rarely looked for by name.
pub const DEFAULT_SKIP_NAMES: &[&str] = &[
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".tox",
];

/// Names `skip_system` leaves out on every platform.
pub const SYSTEM_NAMES: &[&str] = &[
    "$Recycle.Bin",
    "System Volume Information",
    ".DS_Store",
    "Thumbs.db",
    ".Spotlight-V100",
    ".fseventsd",
    ".Trashes",
];

/// Folders that network storage keeps beside the real files: snapshots (each a whole copy of
/// the share, so one share with thirty snapshots would be indexed thirty-one times), recycle
/// bins and thumbnail caches. Synology, QNAP, NetApp, ZFS, btrfs snapper and Samba name them
/// so. `skip_system` leaves these out wherever they show up, ignoring ASCII letter case on
/// every system, together with the folders of single snapshots named by their time
/// (`is_share_copy`).
pub const SHARE_COPY_NAMES: &[&str] = &[
    "#snapshot",
    "#recycle",
    "@eaDir",
    "@Recycle",
    "@Recently-Snapshot",
    ".@__thumb",
    ".snapshot",
    ".snapshots",
    "~snapshot",
    ".zfs",
];

/// Whether `name` is one of `SHARE_COPY_NAMES` (any letter case), or a single snapshot named
/// by its time: `@GMT-2026.10.13-00.00.00` (Samba, Windows previous versions) or
/// `GMT+08-2026.10.13-08.00.02` (Synology), which also show up outside a snapshot folder
/// through a link or a share of the snapshot folder.
pub fn is_share_copy(name: &[u8]) -> bool {
    SHARE_COPY_NAMES
        .iter()
        .any(|n| n.as_bytes().eq_ignore_ascii_case(name))
        || is_snapshot_time(name)
}

/// Whether `name` is a file Android's media store keeps out of sight: one in its trash,
/// `.trashed-<expiry>-<name>`, or one an app is still writing, `.pending-<expiry>-<name>`, the
/// expiry being seconds since 1970. `skip_system` leaves them out on Android, where they sit
/// beside the person's files in shared storage; elsewhere they are left as any file.
pub fn is_media_store_temp(name: &[u8]) -> bool {
    let Some(rest) = name
        .strip_prefix(b".trashed-")
        .or_else(|| name.strip_prefix(b".pending-"))
    else {
        return false;
    };
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    digits > 0 && rest.get(digits) == Some(&b'-') && rest.len() > digits + 1
}

/// `[@]GMT[zone]-yyyy.mm.dd-hh.mm.ss`, the zone being `+08`, `-0530` or `+05:30`.
fn is_snapshot_time(name: &[u8]) -> bool {
    let name = name.strip_prefix(b"@").unwrap_or(name);
    if name.len() < 3 || !name[..3].eq_ignore_ascii_case(b"gmt") {
        return false;
    }
    let rest = &name[3..];
    // `-` and the 19 bytes of the time at the end.
    let Some(zone_len) = rest.len().checked_sub(20) else {
        return false;
    };
    let (zone, time) = rest.split_at(zone_len);
    let time_ok = time[0] == b'-'
        && time[1..].iter().enumerate().all(|(i, &b)| match i {
            4 | 7 | 13 | 16 => b == b'.',
            10 => b == b'-',
            _ => b.is_ascii_digit(),
        });
    let zone_ok = match zone.split_first() {
        None => true,
        Some((sign, offset)) => {
            matches!(sign, b'+' | b'-')
                && (1..=5).contains(&offset.len())
                && offset.first().is_some_and(u8::is_ascii_digit)
                && offset.iter().all(|&b| b.is_ascii_digit() || b == b':')
        }
    };
    time_ok && zone_ok
}

impl Default for IndexSettings {
    fn default() -> IndexSettings {
        IndexSettings {
            skip_names: DEFAULT_SKIP_NAMES.iter().map(|s| s.to_string()).collect(),
            places: Vec::new(),
            skip_system: true,
            skip_hidden: false,
            show_unreadable: true,
            attributes: Attributes::default(),
            background: Background::default(),
            // Daily, as Everything does.
            share_rescan_hours: 24,
            own_smb_client: true,
            admin_access: false,
            share_listings: false,
            before_places: false,
        }
    }
}

/// What the last full walk left out, for showing the settings' effect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalkReport {
    /// Each of `skip_names`, with the entries it left out (a folder counts once, not with
    /// what is below it).
    pub skipped_by_name: Vec<(String, u64)>,
    pub skipped_hidden: u64,
    pub skipped_system: u64,
    /// Folders that could not be listed.
    pub unreadable: u64,
}

const HEADER: &str = "# Dizzy Spell indexing settings. One `key = value` per line; \
skip_name, index and leave_out repeat.";

/// The line that marks a file written since places: one without it is upgraded once
/// (`IndexSettings::before_places`).
const PLACES_LISTED: &str = "places = listed";

impl IndexSettings {
    /// The settings as text, for `save`.
    pub fn to_text(&self) -> io::Result<String> {
        let mut s = String::new();
        s.push_str(HEADER);
        s.push('\n');
        for n in &self.skip_names {
            line(&mut s, "skip_name", n)?;
        }
        s.push_str(PLACES_LISTED);
        s.push('\n');
        for p in &self.places {
            let Some(t) = p.path.to_str() else {
                return Err(invalid(format!(
                    "{} is not valid Unicode",
                    p.path.display()
                )));
            };
            line(&mut s, if p.index { "index" } else { "leave_out" }, t)?;
        }
        let b = |s: &mut String, k: &str, v: bool| s.push_str(&format!("{k} = {v}\n"));
        b(&mut s, "skip_system", self.skip_system);
        b(&mut s, "skip_hidden", self.skip_hidden);
        b(&mut s, "show_unreadable", self.show_unreadable);
        b(&mut s, "attribute_created", self.attributes.created);
        b(&mut s, "attribute_accessed", self.attributes.accessed);
        b(&mut s, "attribute_flags", self.attributes.flags);
        b(&mut s, "attribute_owner", self.attributes.owner);
        s.push_str(&format!(
            "share_rescan_hours = {}\n",
            self.share_rescan_hours
        ));
        b(
            &mut s,
            "background_low_priority",
            self.background.low_priority,
        );
        b(
            &mut s,
            "background_wait_for_idle",
            self.background.wait_for_idle,
        );
        b(&mut s, "own_smb_client", self.own_smb_client);
        b(&mut s, "admin_access", self.admin_access);
        b(&mut s, "share_listings", self.share_listings);
        Ok(s)
    }

    /// Settings from text written by `to_text`. Missing switches take their defaults; missing
    /// lists are empty, so an emptied list stays empty. Unknown keys are ignored, so an older
    /// version reads a newer file. Text with no setting at all is refused: it is what a write
    /// cut short leaves, not settings with nothing in them.
    pub fn from_text(text: &str) -> io::Result<IndexSettings> {
        let mut s = IndexSettings {
            skip_names: Vec::new(),
            ..IndexSettings::default()
        };
        let mut listed = false;
        let flag = |v: &str| match v {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err("expected true or false"),
        };
        oskit::conf::read(text, |k, v| {
            match k {
                "skip_name" => s.skip_names.push(v.to_string()),
                "places" => listed = true,
                "index" => {
                    listed = true;
                    s.places.push(Place::index(v));
                }
                "leave_out" => {
                    listed = true;
                    s.places.push(Place::leave_out(v));
                }
                // What files before places called a Leave out.
                "skip_path" => s.places.push(Place::leave_out(v)),
                "skip_system" => s.skip_system = flag(v)?,
                "skip_hidden" => s.skip_hidden = flag(v)?,
                "show_unreadable" => s.show_unreadable = flag(v)?,
                "attribute_created" => s.attributes.created = flag(v)?,
                "attribute_accessed" => s.attributes.accessed = flag(v)?,
                "attribute_flags" => s.attributes.flags = flag(v)?,
                "attribute_owner" => s.attributes.owner = flag(v)?,
                "share_rescan_hours" => {
                    s.share_rescan_hours =
                        v.parse().map_err(|_| "expected a whole number of hours")?
                }
                "background_low_priority" => s.background.low_priority = flag(v)?,
                "background_wait_for_idle" => s.background.wait_for_idle = flag(v)?,
                "own_smb_client" => s.own_smb_client = flag(v)?,
                "admin_access" => s.admin_access = flag(v)?,
                "share_listings" => s.share_listings = flag(v)?,
                _ => {}
            }
            Ok(())
        })?;
        s.before_places = !listed;
        Ok(s)
    }

    /// Whether walking with `other` leaves out and keeps exactly what walking with these
    /// does: they differ at most in what only the watcher uses.
    pub fn same_walk(&self, other: &IndexSettings) -> bool {
        self.same_walk_but_places(other) && self.places == other.places
    }

    /// Whether walking with `other` differs from walking with these at most in the places
    /// (`places`): a change a running watcher can make itself (`WatchHandle::change_places`),
    /// walking only what it adds and dropping what it leaves out.
    pub fn same_walk_but_places(&self, other: &IndexSettings) -> bool {
        let IndexSettings {
            skip_names,
            places: _,
            skip_system,
            skip_hidden,
            show_unreadable,
            attributes,
            share_rescan_hours: _,
            background: _,
            own_smb_client: _,
            admin_access: _,
            share_listings: _,
            before_places: _,
        } = self;
        *skip_names == other.skip_names
            && *skip_system == other.skip_system
            && *skip_hidden == other.skip_hidden
            && *show_unreadable == other.show_unreadable
            && *attributes == other.attributes
    }

    /// `share_rescan_hours` as the watcher takes it.
    pub fn share_rescan(&self) -> Option<std::time::Duration> {
        (self.share_rescan_hours > 0)
            .then(|| std::time::Duration::from_secs(u64::from(self.share_rescan_hours) * 3600))
    }

    /// These settings with the ones that change no walk (`same_walk`) at their defaults: what
    /// the watcher's settings key is taken of, so that the saved full listing of the shares and
    /// the change journal's mark outlive a new rescan interval or background setting. The
    /// defaults, not a narrower form, so that the key of settings at their defaults is the one
    /// earlier releases took.
    pub(crate) fn walk_part(&self) -> IndexSettings {
        let d = IndexSettings::default();
        IndexSettings {
            share_rescan_hours: d.share_rescan_hours,
            background: d.background,
            own_smb_client: d.own_smb_client,
            admin_access: d.admin_access,
            share_listings: d.share_listings,
            ..self.clone()
        }
    }

    /// Read settings saved at `path`; the defaults when there is no file.
    pub fn load(path: &Path) -> io::Result<IndexSettings> {
        match std::fs::read_to_string(path) {
            Ok(t) => IndexSettings::from_text(&t),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(IndexSettings::default()),
            Err(e) => Err(e),
        }
    }

    /// Save to `path`, replacing it whole.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = self.to_text()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        oskit::file::replace(path, text.as_bytes())
    }
}

fn line(s: &mut String, k: &str, v: &str) -> io::Result<()> {
    if v.contains(['\n', '\r']) || v.trim() != v || v.is_empty() {
        return Err(invalid(format!(
            "{k} {v:?} is empty, has a line break, or starts or ends with a space"
        )));
    }
    s.push_str(&format!("{k} = {v}\n"));
    Ok(())
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Whether names compare without case on this platform.
const FOLD: bool = cfg!(any(windows, target_os = "macos"));

/// A name pattern with `*` (any run) and `?` (one byte).
#[derive(Clone, Debug)]
pub(crate) struct Pattern {
    bytes: Vec<u8>,
    plain: bool,
}

impl Pattern {
    pub fn new(p: &str) -> Pattern {
        let mut bytes = p.as_bytes().to_vec();
        if FOLD {
            bytes.make_ascii_lowercase();
        }
        let plain = !bytes.iter().any(|&b| b == b'*' || b == b'?');
        Pattern { bytes, plain }
    }

    pub fn matches(&self, name: &[u8]) -> bool {
        let eq = |a: u8, b: u8| {
            if FOLD {
                a.to_ascii_lowercase() == b
            } else {
                a == b
            }
        };
        if self.plain {
            return name.len() == self.bytes.len()
                && name.iter().zip(&self.bytes).all(|(&a, &b)| eq(a, b));
        }
        // Greedy match with one backtrack point: linear for globs with `*`.
        let (p, n) = (&self.bytes, name);
        let (mut pi, mut ni) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while ni < n.len() {
            if pi < p.len() && (p[pi] == b'?' || (p[pi] != b'*' && eq(n[ni], p[pi]))) {
                pi += 1;
                ni += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star = Some((pi, ni));
                pi += 1;
            } else if let Some((sp, sn)) = star {
                pi = sp + 1;
                ni = sn + 1;
                star = Some((sp, sn + 1));
            } else {
                return false;
            }
        }
        p[pi..].iter().all(|&b| b == b'*')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_store_temp_files() {
        for yes in [
            ".trashed-1767225600-IMG_0001.jpg",
            ".pending-1767225600-report.pdf",
            ".trashed-1-a",
        ] {
            assert!(is_media_store_temp(yes.as_bytes()), "{yes}");
        }
        for no in [
            ".trashed-",
            ".trashed-123",
            ".trashed-123-",
            ".trashed-abc-name",
            ".pending-",
            "trashed-123-name",
            ".Trashed-123-name",
            ".trash",
            "IMG_0001.jpg",
        ] {
            assert!(!is_media_store_temp(no.as_bytes()), "{no}");
        }
    }

    #[test]
    fn share_copies() {
        let yes = [
            "#snapshot",
            "#SNAPSHOT",
            "@eaDir",
            "@eadir",
            ".zfs",
            ".snapshots",
            "@Recycle",
            "@GMT-2026.10.13-00.00.00",
            "@gmt-2026.10.13-00.00.00",
            "GMT+08-2026.10.13-08.00.02",
            "GMT-0530-2026.10.13-08.00.02",
            "GMT+05:30-2026.10.13-08.00.02",
        ];
        let no = [
            "snapshot",
            "eaDir",
            "zfs",
            "GMT",
            "@GMT-2026.10.13",
            "GMT+08-2026.10.13-08.00.0x",
            "GMT*08-2026.10.13-08.00.02",
            "GMT+-2026.10.13-08.00.02",
            "GMT+0812345-2026.10.13-08.00.02",
            "report @GMT-2026.10.13-00.00.00",
            "@GMT-2026-10-13-00.00.00",
        ];
        for n in yes {
            assert!(is_share_copy(n.as_bytes()), "{n}");
        }
        for n in no {
            assert!(!is_share_copy(n.as_bytes()), "{n}");
        }
    }

    #[test]
    fn globs() {
        let m = |p: &str, n: &str| Pattern::new(p).matches(n.as_bytes());
        assert!(m("node_modules", "node_modules"));
        assert!(!m("node_modules", "node_modules2"));
        assert!(m("*.tmp", "a.tmp"));
        assert!(m("*.tmp", ".tmp"));
        assert!(!m("*.tmp", "a.tmpx"));
        assert!(m("a*b*c", "aXbYbZc"));
        assert!(!m("a*b*c", "aXbYbZ"));
        assert!(m("?.txt", "a.txt"));
        assert!(!m("?.txt", "ab.txt"));
        assert!(m("*", ""));
        assert!(!m("", "a"));
        assert_eq!(m("Thumbs.db", "thumbs.db"), FOLD);
    }

    #[test]
    fn text_round_trips() {
        let mut s = IndexSettings::default();
        s.places.push(Place::leave_out("/a b/c"));
        s.places.push(Place::index("/a b/c/d"));
        s.skip_hidden = true;
        s.attributes.created = false;
        s.attributes.flags = true;
        s.share_rescan_hours = 0;
        assert_eq!(IndexSettings::from_text(&s.to_text().unwrap()).unwrap(), s);
        assert!(IndexSettings::from_text("share_rescan_hours = daily").is_err());
        // Folders skipped before places are places marked Leave out.
        let before = IndexSettings::from_text("skip_path = /x\n").unwrap();
        assert_eq!(before.places, vec![Place::leave_out("/x")]);
        assert!(before.before_places);
        // A file written since is never upgraded again, even with no folder marked Index.
        let none = IndexSettings {
            places: vec![Place::leave_out("/x")],
            ..IndexSettings::default()
        };
        let read = IndexSettings::from_text(&none.to_text().unwrap()).unwrap();
        assert!(!read.before_places);
        assert_eq!(read, none);
        assert!(IndexSettings::default()
            .to_text()
            .unwrap()
            .contains(PLACES_LISTED));
        // A file from before the setting rescans daily.
        let old = IndexSettings::from_text("skip_hidden = true\n").unwrap();
        assert_eq!(old.share_rescan_hours, 24);
        assert!(old.same_walk(&IndexSettings {
            share_rescan_hours: 1,
            ..old.clone()
        }));
        assert!(!old.same_walk(&IndexSettings {
            skip_hidden: false,
            ..old.clone()
        }));
        s.background.wait_for_idle = false;
        assert_eq!(IndexSettings::from_text(&s.to_text().unwrap()).unwrap(), s);
        assert!(s.same_walk(&IndexSettings {
            background: Background::default(),
            ..s.clone()
        }));
        // Own SMB client: on unless a file says off, and changing it walks nothing again.
        assert!(old.own_smb_client);
        s.own_smb_client = false;
        assert_eq!(IndexSettings::from_text(&s.to_text().unwrap()).unwrap(), s);
        assert!(s.same_walk(&IndexSettings {
            own_smb_client: true,
            ..s.clone()
        }));
        assert!(s.walk_part().own_smb_client);
        // Administrator access: off unless a file says on, and changing it walks nothing again.
        assert!(!old.admin_access);
        s.admin_access = true;
        assert_eq!(IndexSettings::from_text(&s.to_text().unwrap()).unwrap(), s);
        assert!(s.same_walk(&IndexSettings {
            admin_access: false,
            ..s.clone()
        }));
        assert!(!s.walk_part().admin_access);
        assert!(!s.same_walk(&IndexSettings::default()));
        let empty = IndexSettings {
            skip_names: Vec::new(),
            ..IndexSettings::default()
        };
        assert_eq!(
            IndexSettings::from_text(&empty.to_text().unwrap()).unwrap(),
            empty
        );
        assert!(IndexSettings::from_text("skip_hidden = maybe").is_err());
        assert!(IndexSettings::from_text("future_key = 1\n").is_ok());
        for none in ["", "\n", HEADER] {
            assert!(IndexSettings::from_text(none).is_err(), "{none:?}");
        }
        let bad = IndexSettings {
            skip_names: vec!["a\nb".into()],
            ..IndexSettings::default()
        };
        assert!(bad.to_text().is_err());
    }

    #[test]
    fn attributes_map_to_the_set_the_index_keeps() {
        assert!(Attributes::default().set().contains(AttrSet::CREATED));
        let off = Attributes::NONE;
        let always = off.set();
        assert_eq!(always.is_empty(), !cfg!(windows));
        assert!(!always.has_columns());
        let on = Attributes {
            created: true,
            accessed: true,
            flags: true,
            owner: true,
        };
        let s = on.set();
        for a in [AttrSet::CREATED, AttrSet::ACCESSED, AttrSet::FLAGS] {
            assert!(s.contains(a));
        }
        assert_eq!(s.contains(AttrSet::OWNER), !cfg!(windows));
        let owner_only = Attributes { owner: true, ..off };
        assert_eq!(owner_only.set() == always, cfg!(windows));
        assert_eq!(owner_only.not_indexed().is_some(), cfg!(windows));
    }

    /// Where owner is not indexed (Windows), turning it on keeps the rest and says why; checked
    /// on every platform through the platform switch.
    #[test]
    fn an_owner_that_is_not_indexed_keeps_the_rest_and_says_why() {
        let on = Attributes {
            created: true,
            accessed: false,
            flags: true,
            owner: true,
        };
        let rest = AttrSet::CREATED.union(AttrSet::FLAGS);
        assert_eq!(on.set_where(false), rest);
        assert_eq!(on.set_where(true), rest.union(AttrSet::OWNER));
        let why = on.not_indexed_where(false).unwrap();
        assert!(why.contains("owner") && why.contains("Windows"), "{why}");
        assert_eq!(on.not_indexed_where(true), None);
        let no_owner = Attributes { owner: false, ..on };
        assert_eq!(no_owner.not_indexed_where(false), None);
        assert_eq!(no_owner.set_where(false), rest);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let d = testkit::TempDir::new();
        let p = d.path().join("x/indexing.conf");
        assert_eq!(IndexSettings::load(&p).unwrap(), IndexSettings::default());
        let s = IndexSettings {
            skip_names: vec!["*.log".into()],
            ..IndexSettings::default()
        };
        s.save(&p).unwrap();
        assert_eq!(IndexSettings::load(&p).unwrap(), s);
    }
}
