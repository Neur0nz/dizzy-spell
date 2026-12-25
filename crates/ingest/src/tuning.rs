//! What a benchmark can change of how folders are listed, to compare one way with another. The
//! app changes none of it.

use std::sync::OnceLock;

/// How folders are listed, for the whole process.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Tuning {
    /// Folders are listed through handles of our own, each opened by its name in its parent's
    /// (`find::read_dir_in` on a local disk on Windows, `dirfd::read_dir_in` on Linux), rather
    /// than by `fs::read_dir` and the whole path.
    pub local_handles: bool,
    /// `local_handles` for folders on a share (with `large_fetch`): off until measured.
    pub share_handles: bool,
    /// Folders on a Windows share are listed with large buffers (`find`: 64 KB, growing to
    /// `max_buffer` for a large folder), so that a folder of a few thousand files takes a
    /// query or two instead of one per 4 KB of names.
    pub large_fetch: bool,
    /// The most bytes one query asks for. Servers take 1 MiB at least (Samba and Windows
    /// announce 1 to 8 MiB as their largest transaction); a folder larger than that takes more
    /// queries. Used within bounds, rounded down to a multiple of 8 (`find`).
    pub max_buffer: usize,
    /// A walk of local disks starts more workers while CPUs sit idle (`walk::grow`).
    pub grow_local: bool,
    /// A walk with no share goes depth first: each worker lists the last child folder of the
    /// folder it listed next, and hands the others on at once, instead of handing on all of a
    /// batch's child folders when the batch is done.
    pub depth_first: bool,
    /// The most connections of our own SMB client to one server: a server that serves each
    /// with one process (Samba) lists on as many cores; Windows' server takes any number. 4
    /// listed the 182k entries of a Samba share in 1.7 s, one in 3.4 s (4-core machine,
    /// 2026-12-13). A server gets more than one only while a walk keeps folders waiting
    /// (`smbwalk::GROW_AT`).
    pub smb_connections: usize,
}

const APP: Tuning = Tuning {
    local_handles: true,
    share_handles: false,
    large_fetch: true,
    max_buffer: 1024 * 1024,
    grow_local: true,
    depth_first: true,
    smb_connections: 4,
};

static NOW: OnceLock<Tuning> = OnceLock::new();

pub(crate) fn tuning() -> &'static Tuning {
    NOW.get_or_init(|| APP)
}

/// Have this process list folders as the environment says, for the examples that time walks.
/// Call before the first walk:
///
/// - `STD_LIST=1`: local folders with `fs::read_dir` by path.
/// - `BREADTH=1`: hand on a batch's child folders when the batch is done, not depth first.
/// - `NO_GROW=1`: add no workers while CPUs sit idle.
/// - `SHARE_REL=1`: open a share's folders by name in their parents'.
/// - `LARGE=0`: share folders on Windows with std's 4 KB buffers.
/// - `BUF=n`: the most bytes one share listing query asks for (1 MiB by default; 65536 is
///   what `FIND_FIRST_EX_LARGE_FETCH` asks for).
/// - `WIN_SMB=1`: shares with Windows' client instead of our own.
/// - `SMB_CONNS=n`: our client's connections to a server.
#[doc(hidden)]
pub fn tune_from_env() {
    let set = |name| std::env::var_os(name).is_some();
    let number = |name| std::env::var(name).ok().and_then(|n| n.parse().ok());
    let tuning = Tuning {
        local_handles: !set("STD_LIST"),
        share_handles: set("SHARE_REL"),
        large_fetch: !std::env::var("LARGE").is_ok_and(|v| v == "0"),
        max_buffer: number("BUF").unwrap_or(APP.max_buffer),
        grow_local: !set("NO_GROW"),
        depth_first: !set("BREADTH"),
        smb_connections: number("SMB_CONNS").unwrap_or(APP.smb_connections).max(1),
    };
    NOW.set(tuning).expect("called before the first walk");
    #[cfg(windows)]
    if set("WIN_SMB") {
        crate::smb::OWN_SMB.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}
