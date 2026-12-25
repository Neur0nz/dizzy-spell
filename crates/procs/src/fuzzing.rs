//! The law of the fuzz target `processes`: what the system writes of its processes is read as it
//! was written, and anything else is read as something or nothing, never beyond its end and
//! without a panic.

use super::entries::{entries, Entry};
use super::linux::{self, Node, Spent, Stat};
use super::shared::{Meter, COMMAND};
use proptest::collection::vec;
use proptest::prelude::*;
use std::mem::offset_of;

/// The entry point of the fuzz target: the bytes as each of the files, and as a seed for lists and
/// files in their right form.
pub fn fuzz_one(data: &[u8]) {
    any_bytes(data);
    testkit::run_bytes(data, list(), list_is_read);
    testkit::run_bytes(data, files(), files_are_read);
    testkit::run_bytes(data, times(), shares_are_shares);
}

/// Whatever a file holds.
fn any_bytes(data: &[u8]) {
    if let Some(stat) = linux::parse(data) {
        assert!(stat.comm.len() < data.len());
        stat.program();
    }
    linux::pages(data);
    linux::processor(data);
    linux::memory(data);
    linux::mapping(data);
    let command = linux::joined(data);
    assert!(command.is_none_or(|c| {
        let odd = c.is_empty() || c.contains(char::is_control) || c.trim() != &*c;
        !odd && c.len() <= COMMAND
    }));
    // As a command line, with its start as the name that Linux cut: the whole name has that too.
    let comm = &data[..data.len().min(linux::COMM)];
    let name = linux::name(comm, None, data);
    assert!(name.starts_with(&*String::from_utf8_lossy(comm)) || comm.len() == linux::COMM);
}

/// The files of a process, by what they say.
#[derive(Clone, Debug)]
pub struct Files {
    comm: Vec<u8>,
    state: u8,
    parent: u32,
    flags: u32,
    threads: u32,
    /// The rest of the numbers of `stat`, from the fourth.
    numbers: Vec<u64>,
    device: (u32, u32),
    inode: u64,
    path: String,
    /// Where `stat` is cut.
    cut: prop::sample::Index,
}

pub fn files() -> impl Strategy<Value = Files> + Clone {
    // Larger ones have a sum that is held at the most a number may be.
    let numbers = vec(prop_oneof![0..5u64, 0..u64::MAX / 2], 52);
    // What makes a name look like the end of one.
    let odd = prop_oneof![any::<u8>(), prop::sample::select(b"() \n\0S1".to_vec())];
    (
        vec(odd, 0..16),
        prop::sample::select(b"RSDZTtXI".to_vec()),
        any::<(u32, u32, u32)>(),
        numbers,
        any::<((u32, u32), u64)>(),
        "(/[^\n\r]{0,20}){0,3}",
        any::<prop::sample::Index>(),
    )
        .prop_map(
            |(comm, state, ids, numbers, (device, inode), path, cut)| Files {
                comm,
                state,
                parent: ids.0,
                flags: ids.1,
                threads: ids.2,
                numbers,
                device,
                inode,
                path: path.trim_end().into(),
                cut,
            },
        )
}

pub fn files_are_read(f: Files) -> Result<(), TestCaseError> {
    // As proc(5) numbers the fields.
    let field = |n: usize| match n {
        4 => f.parent.into(),
        9 => f.flags.into(),
        20 => f.threads.into(),
        n => f.numbers[n - 1],
    };
    let mut stat = b"42 (".to_vec();
    stat.extend(&f.comm);
    stat.extend([b')', b' ', f.state]);
    for n in 4..=52 {
        stat.extend(format!(" {}", field(n)).bytes());
    }
    stat.push(b'\n');
    let want = Stat {
        comm: &f.comm,
        state: f.state,
        parent: f.parent,
        flags: f.flags,
        spent: Spent {
            used: field(14) + field(15),
            faults: field(10) + field(12),
            resident: field(24),
        },
        threads: f.threads,
        started: field(22),
        stack: field(28),
    };
    prop_assert_eq!(linux::parse(&stat), Some(want));
    // One that is cut short is of nothing, or says less.
    linux::parse(&stat[..f.cut.index(stat.len())]);

    let statm = format!("{} {} {} 1 0 5 0\n", field(1), field(24), field(3));
    let own = field(24).saturating_sub(field(3));
    prop_assert_eq!(linux::pages(statm.as_bytes()), Some(own));

    let ((major, minor), inode, path) = (f.device, f.inode, &f.path);
    let line = format!("7f00-7f01 r-xp 00000000 {major:02x}:{minor:02x} {inode}    {path}\n");
    let node = Node {
        device: f.device,
        inode,
    };
    let want = (inode != 0).then_some((node, &**path));
    prop_assert_eq!(linux::mapping(line.as_bytes()), want);
    Ok(())
}

/// A process in Windows' list.
#[derive(Clone, Debug)]
pub struct Listed {
    name: Vec<u16>,
    /// The bytes from it to the next, if not the right ones.
    next: Option<u32>,
    /// The bytes that its name takes, if not the right ones.
    length: Option<u16>,
    /// How far from its place its name is said to be.
    off: i64,
    id: u32,
    threads: u32,
}

pub fn list() -> impl Strategy<Value = (Vec<Listed>, prop::sample::Index)> + Clone {
    let mostly = |odd: BoxedStrategy<u32>| prop_oneof![4 => Just(None), 1 => odd.prop_map(Some)];
    let next = prop_oneof![0..600u32, any::<u32>()].boxed();
    let length = prop_oneof![0..80u32, 0..=u32::from(u16::MAX)].boxed();
    let off = prop_oneof![4 => Just(0), 1 => -900..900i64, 1 => any::<i64>()];
    let one = (
        vec(any::<u16>(), 0..12),
        mostly(next),
        mostly(length),
        off,
        any::<(u32, u32)>(),
    );
    let one = one.prop_map(|(name, next, length, off, (id, threads))| Listed {
        name,
        next,
        length: length.map(|l| l as u16),
        off,
        id,
        threads,
    });
    (vec(one, 0..6), any::<prop::sample::Index>())
}

/// Read as a plain reader of its bytes does, which knows no pointer.
pub fn list_is_read((all, cut): (Vec<Listed>, prop::sample::Index)) -> Result<(), TestCaseError> {
    const HEAD: usize = size_of::<Entry>().next_multiple_of(8);
    const EACH: usize = HEAD + 24;
    // Cut anywhere, half of the time.
    let whole = all.len() * EACH / 8;
    let mut list = vec![0u64; whole.min(cut.index(whole * 2 + 1))];
    let start = list.as_ptr() as usize;
    let mut bytes = vec![0u8; all.len() * EACH];
    let mut put = |at: usize, what: &[u8]| bytes[at..at + what.len()].copy_from_slice(what);
    for (i, p) in all.iter().enumerate() {
        let at = i * EACH;
        let last = i + 1 == all.len();
        let next = p.next.unwrap_or(if last { 0 } else { EACH as u32 });
        let length = p.length.unwrap_or(p.name.len() as u16 * 2);
        let units = (start + at + HEAD).wrapping_add_signed(p.off as isize);
        put(at + offset_of!(Entry, next), &next.to_ne_bytes());
        put(at + offset_of!(Entry, threads), &p.threads.to_ne_bytes());
        put(at + offset_of!(Entry, name), &length.to_ne_bytes());
        let pointer = offset_of!(Entry, name) + offset_of!(super::entries::Text, units);
        put(at + pointer, &units.to_ne_bytes());
        put(at + offset_of!(Entry, id), &(p.id as usize).to_ne_bytes());
        for (j, unit) in p.name.iter().enumerate() {
            put(at + HEAD + j * 2, &unit.to_ne_bytes());
        }
    }
    bytes.truncate(list.len() * 8);
    for (word, eight) in list.iter_mut().zip(bytes.as_chunks().0) {
        *word = u64::from_ne_bytes(*eight);
    }

    let four = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
    let eight = |at: usize| usize::from_ne_bytes(bytes[at..at + 8].try_into().unwrap());
    let mut want = Vec::new();
    let mut at = 0u64;
    while at + size_of::<Entry>() as u64 <= bytes.len() as u64 {
        let here = at as usize;
        let name = here + offset_of!(Entry, name);
        let length = u16::from_ne_bytes([bytes[name], bytes[name + 1]]) as i128;
        let from = eight(name + 8) as i128 - start as i128;
        let within = from >= 0 && from % 2 == 0 && from + length <= bytes.len() as i128;
        let text = match within {
            true => &bytes[from as usize..(from + length) as usize],
            false => &[],
        };
        let units = text.as_chunks().0.iter().map(|u| u16::from_ne_bytes(*u));
        want.push((
            eight(here + offset_of!(Entry, id)),
            four(here + offset_of!(Entry, threads)),
            units.collect::<Vec<u16>>(),
        ));
        match four(here + offset_of!(Entry, next)) {
            0 => break,
            next => at += u64::from(next),
        }
    }
    let read = entries(&list).map(|(e, name)| (e.id as usize, e.threads, name.to_vec()));
    prop_assert_eq!(read.collect::<Vec<_>>(), want);
    Ok(())
}

/// What a clock said at each reading: how far on something was and how far all were, mostly
/// further than before.
pub fn times() -> impl Strategy<Value = Vec<(u64, u64)>> + Clone {
    let step = prop_oneof![0..200u64, any::<u64>()];
    let goes_on = vec((step.clone(), step), 0..12).prop_map(|steps| {
        let next = |now: &mut (u64, u64), by: (u64, u64)| {
            *now = (now.0.wrapping_add(by.0), now.1.wrapping_add(by.1));
            Some(*now)
        };
        steps.into_iter().scan((0, 0), next).collect::<Vec<_>>()
    });
    prop_oneof![goes_on, vec(any::<(u64, u64)>(), 0..12)]
}

/// Whatever the clocks say, a share is no more than the whole, and there is none before the
/// second reading.
pub fn shares_are_shares(times: Vec<(u64, u64)>) -> Result<(), TestCaseError> {
    let mut meter = Meter::default();
    for (i, (used, total)) in times.into_iter().enumerate() {
        let share = meter.read(used, total, 1);
        prop_assert!(share.is_none_or(|s| i > 0 && s <= 1000), "{share:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest! {
        #![proptest_config(testkit::config(2000))]

        #[test]
        fn a_list_is_read_to_its_end_and_no_further(l in list()) {
            list_is_read(l)?;
        }

        #[test]
        fn files_are_read_as_they_were_written(f in files()) {
            files_are_read(f)?;
        }

        #[test]
        fn whatever_a_file_holds_is_read(data in vec(any::<u8>(), 0..700)) {
            any_bytes(&data);
        }

        #[test]
        fn a_share_is_no_more_than_the_whole(t in times()) {
            shares_are_shares(t)?;
        }
    }

    #[test]
    fn saved_fuzz_inputs_still_pass() {
        testkit::replay_bytes("processes", fuzz_one);
    }
}
