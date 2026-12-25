//! How long the list of running programs takes, without the reading (`procs`' example `read` has
//! that): `cargo run -p dizzy-appcore --profile gate --example programs [processes]`.
//!
//! The processes are made up: of ten, four are a browser and its helpers, two a script's, and the
//! rest programs of their own.

use appcore::procs::{By, Id, List, Order, Process, Snapshot};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn made(n: u32) -> Snapshot {
    let process = |i: u32| {
        let group = i / 10;
        let (name, file, parent) = match i % 10 {
            0 => (format!("Browser{group}"), format!("browser{group}"), 1),
            1..=3 => (
                format!("Browser{group}"),
                format!("browser{group}"),
                group * 10 + 2,
            ),
            4 | 5 => (format!("job-{i}.py"), "python3".into(), 1),
            _ => (format!("tool{i}"), format!("tool{i}"), 1),
        };
        Process {
            id: Id {
                pid: i + 2,
                started: i.into(),
            },
            parent,
            command: Some(format!("/usr/lib/{file}/{file} --type=a --of={i}").into()),
            exe: Some(std::path::Path::new(&format!("/usr/lib/{file}/{file}")).into()),
            name: name.into(),
            title: None,
            memory: u64::from(i.wrapping_mul(2_654_435_761)),
            cpu: Some(i % 7),
            own: true,
        }
    };
    Snapshot {
        processes: (0..n).map(process).collect(),
        cpu: Some(100),
        memory: (1 << 33, 1 << 34),
    }
}

/// The middle one of many times.
fn time(what: &str, mut f: impl FnMut(usize)) {
    let mut took: Vec<Duration> = (0..101)
        .map(|i| {
            let start = Instant::now();
            f(i);
            start.elapsed()
        })
        .collect();
    took.sort();
    println!("{what:32} {:?}", took[took.len() / 2]);
}

fn main() {
    let n = std::env::args()
        .nth(1)
        .map_or(400, |n| n.parse().expect("a number"));
    let read = Arc::new(made(n));
    let now = Instant::now();
    let mut list = List::default();
    list.take(read.clone(), false, now);
    println!("{n} processes, {} lines", list.lines().len());
    time("a reading", |_| list.take(read.clone(), false, now));
    let mut by_name = |by| {
        list.set_order(
            Order {
                by,
                reversed: false,
            },
            now,
        )
    };
    time("another order", |i| by_name([By::Name, By::Cpu][i % 2]));
    list.set_order(Order::default(), now);
    list.select(0);
    time("a reading, the order held", |_| {
        list.take(read.clone(), true, now)
    });
    time("a letter", |i| {
        list.search(["bro", "brow"][i % 2], None, now);
    });
    time("a letter that few match", |i| {
        list.search(["l12", "l123"][i % 2], None, now);
    });
    time("a reading, searched", |_| {
        list.take(read.clone(), false, now)
    });
}
