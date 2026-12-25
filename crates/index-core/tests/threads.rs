//! Real threads: the writer thread applying changes from a queue while readers pin snapshots
//! and query them.

use index_core::{
    spawn, validate_snapshot, Base, BuildOptions, Cell, CellKind, EntryInput, Feed, Item,
    RowOptions, RowQuery, SendError, Snapshot, SortKey, ThreadOptions, Writer, WriterOptions,
    NO_PARENT, ROOT,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A small starting tree: three folders with a few files each.
fn base() -> Arc<Base> {
    let names: Vec<String> = (0..30).map(|i| format!("f{i}.txt")).collect();
    let mut inputs: Vec<EntryInput<'_>> = ["a", "b", "c"]
        .iter()
        .map(|n| EntryInput {
            parent: NO_PARENT,
            name: n.as_bytes(),
            is_dir: true,
            size: 0,
            modified: 0,
        })
        .collect();
    for (i, n) in names.iter().enumerate() {
        inputs.push(EntryInput {
            parent: (i % 3) as u32,
            name: n.as_bytes(),
            is_dir: false,
            size: i as u64,
            modified: i as i64,
        });
    }
    let mut opt = BuildOptions::default();
    opt.segment_rows = 8;
    opt.block_rows = 4;
    Arc::new(Base::build(&inputs, &opt).unwrap())
}

/// The i-th change of a fixed sequence, applied to a writer: new files, changed files, new
/// folders, moves and removals, by path.
fn change(w: &mut Writer, i: u64) {
    let mut s = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    s ^= s >> 31;
    let folders: Vec<&[u8]> = vec![b"a", b"b", b"c"];
    let top = folders[(s % 3) as usize];
    let parent = w.resolve(&[top]).unwrap_or(ROOT);
    let name = format!("n{}", s % 50);
    match (s >> 8) % 6 {
        0 | 1 => {
            let _ = w.put_file(parent, name.as_bytes(), i, i as i64);
        }
        2 => {
            w.remove(parent, name.as_bytes());
        }
        3 => {
            let _ = w.put_folder(parent, format!("d{}", s % 7).as_bytes(), i as i64);
        }
        4 => {
            let other = folders[((s >> 16) % 3) as usize];
            let to = w.resolve(&[other]).unwrap_or(ROOT);
            let _ = w.rename(parent, format!("d{}", s % 7).as_bytes(), to, b"moved");
        }
        _ => {
            let _ = w.rename(
                parent,
                name.as_bytes(),
                parent,
                format!("r{}", s % 9).as_bytes(),
            );
        }
    }
}

fn item(i: u64) -> Item {
    Box::new(move |w: &mut Writer| change(w, i))
}

/// Every living entry of a snapshot as paths, depth first.
fn entries(s: &Snapshot) -> Vec<(Vec<Vec<u8>>, bool, u64, i64)> {
    let mut out = Vec::new();
    let mut stack = vec![(ROOT, Vec::new())];
    while let Some((f, prefix)) = stack.pop() {
        for hit in s.children(f).unwrap() {
            let e = s.entry(hit).unwrap();
            let mut p: Vec<Vec<u8>> = prefix.clone();
            p.push(e.name.to_vec());
            out.push((p.clone(), e.is_dir, e.size, e.modified));
            if let Some(c) = e.folder {
                stack.push((c, p));
            }
        }
    }
    out.sort();
    out
}

fn tree_query() -> RowQuery<'static> {
    let mut q = RowQuery::default();
    q.limit = 1000;
    q.order.key = SortKey::Tree;
    q
}

#[test]
fn readers_pin_and_query_while_the_writer_thread_publishes() {
    for kind in [CellKind::LockFree, CellKind::Mutex] {
        let first = Arc::new(Snapshot::new(base()));
        // Small merge limits, so that segment merges run on the thread while readers read.
        let mut wopt = WriterOptions::default();
        wopt.merge_rows = 64;
        wopt.merge_pieces = 4;
        let writer = Writer::new(&first, wopt);
        let (publisher, cell) = Cell::new(first.clone(), 0, 8, kind);
        let mut opt = ThreadOptions::default();
        opt.interval = Duration::from_millis(1);
        opt.cap = 16;
        let (feed, handle) = spawn(writer, publisher, opt);
        let stop = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let r = Cell::reader(&cell).unwrap();
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut last = 0;
                    let mut pins = 0;
                    while !stop.load(Ordering::Relaxed) || pins < 10 {
                        let s = r.pin();
                        assert!(s.version() >= last, "versions never go backwards");
                        last = s.version();
                        assert_eq!(validate_snapshot(&s), Ok(()));
                        let a = s.query(&tree_query(), &RowOptions::default()).unwrap();
                        let b = s.query(&tree_query(), &RowOptions::default()).unwrap();
                        assert_eq!(a, b, "a snapshot answers the same twice");
                        pins += 1;
                    }
                    last
                })
            })
            .collect();
        for i in 0..2000 {
            let mut it = item(i);
            loop {
                match feed.send(it) {
                    Ok(()) => break,
                    Err(SendError::Full) => {
                        // Not the flood test: wait and send the same change again.
                        std::thread::sleep(Duration::from_micros(50));
                        it = item(i);
                    }
                    Err(SendError::Closed) => panic!("the writer thread ended early"),
                }
            }
        }
        drop(feed);
        let writer = handle.join().unwrap();
        assert!(
            writer.merges() > 0,
            "{kind:?}: the thread merged while readers read"
        );
        stop.store(true, Ordering::Relaxed);
        for h in readers {
            h.join().unwrap();
        }
        // The last snapshot equals one writer applying the same changes on one thread.
        let last = Cell::reader(&cell).unwrap().pin();
        let mut plain = Writer::new(&first, WriterOptions::default());
        for i in 0..2000 {
            change(&mut plain, i);
        }
        let want = plain.publish().unwrap();
        assert_eq!(entries(&last), entries(&want), "{kind:?}");
        drop(writer);
    }
}

#[test]
fn a_full_queue_is_reported_and_loses_nothing_it_took() {
    let first = Arc::new(Snapshot::new(base()));
    let writer = Writer::new(&first, WriterOptions::default());
    let (publisher, cell) = Cell::new(first.clone(), 0, 2, CellKind::LockFree);
    let mut opt = ThreadOptions::default();
    opt.capacity = 4;
    opt.interval = Duration::from_millis(5);
    let (feed, handle) = spawn(writer, publisher, opt);
    let mut accepted: Vec<u64> = Vec::new();
    let mut refused = 0;
    for i in 0..400 {
        // Each item is slow, so the producer outruns the writer.
        let slow: Item = Box::new(move |w: &mut Writer| {
            std::thread::sleep(Duration::from_micros(300));
            change(w, i);
        });
        match feed.send(slow) {
            Ok(()) => accepted.push(i),
            Err(SendError::Full) => refused += 1,
            Err(SendError::Closed) => panic!("the writer thread ended early"),
        }
    }
    assert!(refused > 0, "the queue never filled");
    drop::<Feed>(feed);
    handle.join().unwrap();
    let last = Cell::reader(&cell).unwrap().pin();
    let mut plain = Writer::new(&first, WriterOptions::default());
    for &i in &accepted {
        change(&mut plain, i);
    }
    let want = plain.publish().unwrap_or_else(|| first.clone());
    assert_eq!(entries(&last), entries(&want));
}

#[test]
fn an_item_that_panics_costs_its_batch_not_the_thread() {
    let first = Arc::new(Snapshot::new(base()));
    let writer = Writer::new(&first, WriterOptions::default());
    let (publisher, cell) = Cell::new(first.clone(), 0, 2, CellKind::LockFree);
    let mut opt = ThreadOptions::default();
    opt.interval = Duration::from_millis(1);
    let (feed, handle) = spawn(writer, publisher, opt);
    let reader = Cell::reader(&cell).unwrap();
    // The first change is published before the bad item is sent.
    feed.send(item(0)).unwrap();
    while reader.pin().version() == first.version() {
        std::thread::yield_now();
    }
    let bad: Item = Box::new(|w: &mut Writer| {
        let _ = w.put_file(ROOT, b"half-done", 1, 1);
        panic!("an item that fails part way");
    });
    feed.send(bad).unwrap();
    feed.send(item(1)).unwrap();
    drop(feed);
    handle.join().expect("the writer thread survives the panic");
    let mut plain = Writer::new(&first, WriterOptions::default());
    change(&mut plain, 0);
    change(&mut plain, 1);
    let want = plain.publish().unwrap();
    let last = reader.pin();
    assert_eq!(validate_snapshot(&last), Ok(()));
    assert_eq!(entries(&last), entries(&want));
}

/// A reader is moved to the thread that uses it, never shared between threads.
#[allow(dead_code)]
fn a_reader_moves_between_threads() {
    fn send<T: Send>() {}
    send::<index_core::Reader<Snapshot>>();
}
