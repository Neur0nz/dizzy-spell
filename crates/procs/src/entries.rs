//! The list of processes that Windows writes into a buffer, read without a call to the system, so
//! that its tests and the fuzzer run on every system.

use std::ffi::c_void;

/// The start of a `SYSTEM_PROCESS_INFORMATION`, whose published form names few of its fields.
/// It has been so since Windows Vista, and Task Manager reads the same.
#[repr(C)]
#[allow(dead_code)]
pub struct Entry {
    /// Bytes from this one to the next, 0 in the last.
    pub next: u32,
    pub threads: u32,
    pub private_working_set: i64,
    hard_faults: u32,
    most_threads: u32,
    cycles: u64,
    pub created: i64,
    pub user: i64,
    pub kernel: i64,
    pub name: Text,
    priority: i32,
    pub id: *mut c_void,
    pub parent: *mut c_void,
    handles: u32,
    pub session: u32,
    key: usize,
    most_virtual_size: usize,
    virtual_size: usize,
    page_faults: u32,
    most_working_set: usize,
    pub working_set: usize,
}

/// A `UNICODE_STRING`.
#[repr(C)]
#[allow(dead_code)]
pub struct Text {
    /// Bytes, without the zero after it if it has one.
    pub length: u16,
    pub room: u16,
    pub units: *const u16,
}

/// Each process of the list that the system wrote, with its name.
pub fn entries(list: &[u64]) -> impl Iterator<Item = (Entry, &[u16])> {
    let mut at = Some(0usize);
    std::iter::from_fn(move || {
        let from = at?;
        if from.checked_add(size_of::<Entry>())? > size_of_val(list) {
            return None;
        }
        // SAFETY: within the list, by the check above, and plain numbers, for which any bytes
        // are a value. Wine does not align them.
        let entry: Entry = unsafe {
            list.as_ptr()
                .byte_add(from)
                .cast::<Entry>()
                .read_unaligned()
        };
        at = (entry.next != 0)
            .then(|| from.checked_add(entry.next as usize))
            .flatten();
        let name = inside(list, &entry.name);
        Some((entry, name))
    })
}

/// The text of a string that the system wrote into `all`, which is empty if it is elsewhere.
pub fn inside<'a>(all: &'a [u64], s: &Text) -> &'a [u16] {
    let bytes = usize::from(s.length);
    let from = (s.units as usize).checked_sub(all.as_ptr() as usize);
    let room = from.and_then(|from| size_of_val(all).checked_sub(from));
    match (from, room) {
        (Some(from), Some(room)) if from % 2 == 0 && bytes <= room => {
            // SAFETY: within `all` and aligned, by the check above; any two bytes are a unit.
            unsafe { std::slice::from_raw_parts(all.as_ptr().byte_add(from).cast(), bytes / 2) }
        }
        _ => &[],
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use crate::fuzzing::{list, list_is_read};

    /// A few lists for Miri, which sees each byte that is read outside of one, and in which the
    /// property test itself takes minutes.
    #[test]
    fn nothing_beyond_a_list_is_read() {
        for seed in 0..if cfg!(miri) { 12u32 } else { 200 } {
            testkit::run_bytes(&seed.to_le_bytes(), list(), list_is_read);
        }
    }
}
