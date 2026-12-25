//! What takes administrator rights, once the person allows it: on Windows reading whole drives
//! and making their change journals larger, on Linux raising the limit on watched folders.
//!
//! NTFS keeps every file of a drive in one table, which is read in one go where a walk opens
//! each folder (`mft`). Windows lets only administrators read a drive that way. The app never
//! runs with such rights, and leaves nothing running that does: the app starts its own program
//! once more as a helper (`SWITCH`), for which Windows asks the person. The helper reads the
//! tables of the drives it is asked for, hands over the listings, and ends. Or it makes the
//! change journals of the drives it is asked for larger (`lengthen_journals`), and ends.
//!
//! When Windows asks: with the setting on, for a walk of the whole index that the person just
//! caused (a rebuild, settings that need one, another folder for an index that could not be made)
//! and for whole drives they just added. Never at a start or a sign-in, nor for idle work or a
//! repair: the first index and one made in place of a damaged save list every folder. The engine
//! decides that (its `Cause`), and a watcher asks for no walk of its own. With the setting on it
//! asks as well when the person has a drive measured (`measure`). A larger journal has a button
//! of its own, which needs no setting: pressing it is the yes.
//!
//! What the helper gives away: whoever runs it gets the names, sizes and times of what lies in
//! the folders they may list themselves, and of a folder they may not list only how many files
//! are in it and what those take on the disk, all together. It checks that with their own
//! rights, folder by folder with the same access rules (`mft::Volume::send`), having borrowed
//! them from the pipe the two talk through. So starting it gains a program nothing but those
//! sums that it could not read before. It takes no path from its caller, only drives' numbers
//! and files' numbers. All it changes is the size of a change journal: only up, and no further than
//! `reach::most`, which it works out itself.
//!
//! What it does not change: the walk is the same, with the same rules, and finds the same
//! (`table`). It is asked for after the watches are set, so what changes while a table is read
//! comes as an event. Whatever goes wrong here, the walk lists every folder itself: the person
//! says no, a drive has another file system, the helper dies, the table is damaged.
//!
//! On Linux there is no helper: `raise_watch_limit` has the system ask for a password and set one
//! number (`raise`), when the person presses its button. Settings shows that only where folders go
//! without a watch.

#[cfg(windows)]
mod client;
#[cfg(windows)]
pub(crate) use client::place;
#[cfg(windows)]
mod helper;
#[cfg(target_os = "linux")]
mod raise;
#[cfg(windows)]
mod sys;

use crate::table::Tables;
use mft::Want;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The helper's command-line switch.
pub const SWITCH: &str = "--read-drives";

/// Whether this program can be its own helper: it calls `helper_if_asked`. No test does, and
/// none may ask the person anything.
static CAN_HELP: AtomicBool = AtomicBool::new(false);

/// Be the helper, if this program was started as one: true once it is done, and the program is
/// to end. To be called first in `main`, before anything is set up: this may run with
/// administrator rights.
pub fn helper_if_asked() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == SWITCH) {
        #[cfg(windows)]
        helper::run(args);
        return true;
    }
    CAN_HELP.store(true, Relaxed);
    false
}

/// Whether drives can be read with administrator rights here, if the person allows it.
pub fn available() -> bool {
    cfg!(windows) && CAN_HELP.load(Relaxed)
}

/// What is going on before a walk begins to list folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// Windows asks the person.
    Asking,
    /// Parts read of the drives' tables, of how many.
    Table { done: u64, total: u64 },
}

/// How the last try went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LastRead {
    /// Drives read, the entries they gave, and how long it took from the person's yes.
    Read {
        drives: usize,
        entries: u64,
        took: Duration,
    },
    /// The person said no, or Windows did.
    Declined,
    /// No place is on a local NTFS drive.
    NoDrive,
    Failed(String),
}

#[derive(Debug)]
struct State {
    now: Option<Reading>,
    last: Option<LastRead>,
}

static STATE: Mutex<State> = Mutex::new(State {
    now: None,
    last: None,
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is going on now, `None` when no drive is being read.
pub fn reading() -> Option<Reading> {
    state().now
}

/// How the last try in this run of the program went.
pub fn last_read() -> Option<LastRead> {
    state().last.clone()
}

/// Why nothing changed that the person was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotDone {
    /// The person said no, or the system did.
    Declined,
    Failed(String),
}

/// Let the user's programs watch `limit` folders between them, from now on (Linux). The system
/// asks for an administrator's password: takes as long as the person takes to answer.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn raise_watch_limit(limit: u64) -> Result<(), NotDone> {
    #[cfg(target_os = "linux")]
    if CAN_HELP.load(Relaxed) {
        return raise::raise(limit);
    }
    Err(NotDone::Failed("not on this system".into()))
}

/// Make those of the change journals `all` that fall short (`JournalReach::is_short`) as large as
/// each wants; a drive that has none gets one, which is followed from the next start on. Windows
/// asks the person, once for all of them: takes as long as they take to answer. Where some fail,
/// the others are larger all the same.
pub fn lengthen_journals(all: &[crate::JournalReach]) -> Result<(), NotDone> {
    let short: Vec<_> = all.iter().filter(|j| j.is_short()).collect();
    if short.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    if available() {
        return client::lengthen(&short);
    }
    Err(NotDone::Failed("not on this system".into()))
}

/// Those of `trees`, just added to an index, whose table is worth the question to Windows: whole
/// drives of this computer. For less than one the table seldom is, and a share has none.
pub(crate) fn whole_drives(trees: &[PathBuf]) -> Vec<PathBuf> {
    #[cfg(windows)]
    let own = crate::path::on_own_drive;
    #[cfg(not(windows))]
    let own = |_: &std::path::Path| false;
    let whole = |t: &&PathBuf| t.parent().is_none() && own(t);
    trees.iter().filter(whole).cloned().collect()
}

/// The listings of the drives that `roots` are on, as far as they can be had, with what of each
/// entry is `want`ed. `limit`: the most bytes they may take. Takes as long as the person takes to
/// answer Windows, but no more than some minutes, and ends when `cancel` is set.
#[cfg_attr(not(windows), allow(unused_variables))]
pub(crate) fn read(roots: &[PathBuf], want: Want, limit: u64, cancel: &AtomicBool) -> Tables {
    #[cfg(windows)]
    if available() {
        struct Over;
        impl Drop for Over {
            fn drop(&mut self) {
                state().now = None;
            }
        }
        let _over = Over;
        let (tables, last) = client::read(roots, want, limit, cancel);
        // To measure a drive that has no table says nothing of the places.
        let of_places = want != Want::Space || last != Some(LastRead::NoDrive);
        if last.is_some() && of_places {
            state().last = last;
        }
        return tables;
    }
    Tables::default()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Adding a share says nothing of how the last read of a drive went, and asks no server.
    #[test]
    fn only_whole_drives_of_this_computer_are_read_when_added() {
        let trees = [
            r"C:\",
            r"C:\Users",
            r"\\nas\share\",
            r"\\nas\share\films",
            r"\\?\UNC\nas\share\",
        ];
        let got = whole_drives(&trees.map(PathBuf::from));
        assert_eq!(got, [PathBuf::from(r"C:\")]);
    }
}
