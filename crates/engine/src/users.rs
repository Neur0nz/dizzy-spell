//! User names and IDs, for `owner:` and for the owner shown on a row.
//!
//! Read from `/etc/passwd` the first time one is asked for, and kept. A lookup that misses
//! reads the file again when it has changed since, looking at the file's time at most once per
//! `RECHECK`: rows whose owner has no name (a user ID from another system, say) cost no file
//! access each, and a user added meanwhile is found within that time. Users known only to a directory service
//! (LDAP, NIS) are not in that file: their rows show the user ID, and `owner:` takes their ID.
//! Where there is no such file, as on Windows, every owner is shown by its ID.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const PASSWD: &str = "/etc/passwd";

/// How long a miss trusts the users read: within it, another miss looks at nothing.
const RECHECK: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Users {
    by_id: HashMap<u32, String>,
    by_name: HashMap<String, u32>,
    /// The file's modified time when it was read; `None` when it could not be.
    stamp: Option<SystemTime>,
    /// When a miss last looked at the file (or it was read).
    checked: Option<Instant>,
}

/// The users of a passwd file: `name:password:uid:...` per line. Where a name or an ID comes
/// twice, the first line wins, as for the system's own lookups. Comments, and the `+` and `-`
/// lines of NIS, are skipped.
fn parse(text: &str) -> Users {
    let mut u = Users::default();
    for line in text.lines() {
        if line.starts_with(['#', '+', '-']) {
            continue;
        }
        let mut fields = line.split(':');
        let (Some(name), Some(_), Some(id)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let Ok(id) = id.parse::<u32>() else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        u.by_id.entry(id).or_insert_with(|| name.to_string());
        u.by_name.entry(name.to_string()).or_insert(id);
    }
    u
}

fn stamp() -> Option<SystemTime> {
    std::fs::metadata(PASSWD).and_then(|m| m.modified()).ok()
}

fn load() -> Users {
    let stamp = stamp();
    let mut u = std::fs::read_to_string(PASSWD)
        .map(|t| parse(&t))
        .unwrap_or_default();
    u.stamp = stamp;
    u
}

static USERS: Mutex<Option<Users>> = Mutex::new(None);

/// `find` on the kept users; on a miss, on the users read again if the file changed.
fn lookup<T>(find: impl Fn(&Users) -> Option<T>) -> Option<T> {
    let mut kept = USERS.lock().unwrap_or_else(|e| e.into_inner());
    lookup_in(&mut kept, find, Instant::now(), stamp, load)
}

/// `lookup` on `kept`, at time `now`, with the file read through `stamp` and `load`.
fn lookup_in<T>(
    kept: &mut Option<Users>,
    find: impl Fn(&Users) -> Option<T>,
    now: Instant,
    stamp: impl Fn() -> Option<SystemTime>,
    load: impl Fn() -> Users,
) -> Option<T> {
    let users = kept.get_or_insert_with(|| Users {
        checked: Some(now),
        ..load()
    });
    if let Some(found) = find(users) {
        return Some(found);
    }
    if users
        .checked
        .is_some_and(|t| now.saturating_duration_since(t) < RECHECK)
    {
        return None;
    }
    users.checked = Some(now);
    if stamp() == users.stamp {
        return None;
    }
    *users = Users {
        checked: Some(now),
        ..load()
    };
    find(users)
}

/// The name of user `id`, or the ID itself when no name is known.
pub(crate) fn name_of(id: u32) -> String {
    lookup(|u| u.by_id.get(&id).cloned()).unwrap_or_else(|| id.to_string())
}

/// The ID of the user named `name`, exactly as written.
pub(crate) fn id_of(name: &str) -> Option<u32> {
    lookup(|u| u.by_name.get(name).copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passwd_file_gives_names_and_ids() {
        let u = parse(
            "# comment\n\
             root:x:0:0:root:/root:/bin/bash\n\
             alice:x:1000:1000::/home/alice:/bin/sh\n\
             toor:x:0:0::/root:/bin/sh\n\
             alice:x:1001:1001::/home/other:/bin/sh\n\
             +nis::::::\n\
             -gone:x:5:5::/:/bin/sh\n\
             broken:x:notanumber:0::/:/bin/sh\n\
             short:x\n\
             :x:7:7::/:/bin/sh\n\
             \n\
             bob:*:4294967295:0::/:/bin/sh\n",
        );
        assert_eq!(u.by_id.get(&0).map(String::as_str), Some("root"));
        assert_eq!(u.by_name.get("toor"), Some(&0));
        assert_eq!(u.by_name.get("alice"), Some(&1000), "the first line wins");
        assert_eq!(u.by_id.get(&1001).map(String::as_str), Some("alice"));
        assert_eq!(u.by_id.get(&u32::MAX).map(String::as_str), Some("bob"));
        for gone in ["+nis", "-gone", "gone", "broken", "short", ""] {
            assert_eq!(u.by_name.get(gone), None, "{gone}");
        }
        assert_eq!(u.by_id.get(&5), None);
        assert_eq!(u.by_id.get(&7), None);
    }

    #[test]
    fn an_unknown_user_is_shown_by_its_id() {
        // No passwd file gives a name to this ID.
        let unknown = u32::MAX - 12_345;
        if !lookup(|u| Some(u.by_id.contains_key(&unknown))).unwrap() {
            assert_eq!(name_of(unknown), unknown.to_string());
        }
        assert_eq!(id_of("no such user, with spaces"), None);
    }

    /// Misses look at the file at most once per `RECHECK`, and read it again only when it
    /// changed; a user added to it is found after that.
    #[test]
    fn misses_look_at_the_file_at_most_once_per_recheck() {
        use std::cell::Cell;
        let (stats, loads) = (Cell::new(0), Cell::new(0));
        let file = std::cell::RefCell::new(("root:x:0:0::/:/bin/sh\n".to_string(), 1u64));
        let time = |n: u64| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(n));
        let stamp = || {
            stats.set(stats.get() + 1);
            time(file.borrow().1)
        };
        let load = || {
            loads.set(loads.get() + 1);
            let f = file.borrow();
            Users {
                stamp: time(f.1),
                ..parse(&f.0)
            }
        };
        let mut kept = None;
        let t0 = Instant::now();
        let name = |kept: &mut Option<Users>, id: u32, at: Duration| {
            lookup_in(kept, |u| u.by_id.get(&id).cloned(), t0 + at, stamp, load)
        };
        assert_eq!(name(&mut kept, 0, Duration::ZERO).as_deref(), Some("root"));
        assert_eq!((stats.get(), loads.get()), (0, 1));
        // A thousand rows of an unknown owner within RECHECK: no look at the file.
        for i in 0..1000 {
            assert_eq!(name(&mut kept, 4242, Duration::from_micros(i)), None);
        }
        assert_eq!((stats.get(), loads.get()), (0, 1));
        // After RECHECK one look, unchanged: not read again, and trusted for RECHECK more.
        assert_eq!(name(&mut kept, 4242, RECHECK), None);
        assert_eq!((stats.get(), loads.get()), (1, 1));
        assert_eq!(name(&mut kept, 4242, RECHECK + RECHECK / 2), None);
        assert_eq!((stats.get(), loads.get()), (1, 1));
        // The user is added: found at the next look, after RECHECK.
        *file.borrow_mut() = ("root:x:0:0::/:/bin/sh\nnew:x:4242:1::/:/bin/sh\n".into(), 2);
        assert_eq!(name(&mut kept, 4242, RECHECK + RECHECK / 2), None);
        assert_eq!(name(&mut kept, 4242, RECHECK * 2).as_deref(), Some("new"));
        assert_eq!((stats.get(), loads.get()), (2, 2));
        // Hits never look at the file.
        for i in 0..100 {
            assert_eq!(
                name(&mut kept, 4242, RECHECK * 2 + Duration::from_secs(i)).as_deref(),
                Some("new")
            );
        }
        assert_eq!((stats.get(), loads.get()), (2, 2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn root_is_user_zero() {
        if std::fs::read_to_string(PASSWD).is_ok_and(|t| t.starts_with("root:")) {
            assert_eq!(name_of(0), "root");
            assert_eq!(id_of("root"), Some(0));
        }
    }
}
