//! What runs, by the memory it takes, and how long a reading takes.
//!
//!     cargo run -p procs --profile gate --example read

use std::time::{Duration, Instant};

fn main() -> std::io::Result<()> {
    let mut reader = procs::Reader::default();
    let start = Instant::now();
    reader.read()?;
    let first = start.elapsed();
    std::thread::sleep(Duration::from_millis(500));
    let mut all = reader.read()?;
    let mut times: Vec<Duration> = (0..20)
        .map(|_| {
            let start = Instant::now();
            reader.read().map(|_| start.elapsed())
        })
        .collect::<Result<_, _>>()?;
    times.sort();

    let share = |c: Option<u32>| c.map_or("-".into(), |c| format!("{:.1}", f64::from(c) / 10.0));
    all.processes.sort_by_key(|p| std::cmp::Reverse(p.memory));
    println!("     pid  own    MiB   cpu%  name");
    for p in &all.processes {
        println!(
            "{:8}  {}  {:7.1}  {:>5}  {}{}  {}",
            p.id.pid,
            if p.own { "yes" } else { " no" },
            p.memory as f64 / f64::from(1 << 20),
            share(p.cpu),
            p.name,
            p.title
                .as_ref()
                .map_or(String::new(), |t| format!(" ({t})")),
            p.command.as_deref().unwrap_or_default(),
        );
    }
    let gib = |b| b as f64 / f64::from(1 << 30);
    println!(
        "{} processes, {}% of the processors, {:.1} of {:.1} GiB",
        all.processes.len(),
        share(all.cpu),
        gib(all.memory.0),
        gib(all.memory.1),
    );
    println!(
        "first reading {first:.1?}, then {:.1?} (median of 20)",
        times[10]
    );
    Ok(())
}
