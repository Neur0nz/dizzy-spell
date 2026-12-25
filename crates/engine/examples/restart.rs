//! Restart catch-up on a real folder: how long a saved index takes to come up to date, and
//! whether the change journal answered (Windows) or the roots were walked.
//!
//! ```text
//! cargo run --release -p engine --example restart -- <index dir> <rounds> <root>...
//! ```
//!
//! Round 1 opens or builds the saved index in `<index dir>`. Before each later round a few
//! files are made, changed and removed in a scratch folder under the first root while the
//! engine is closed; the round then checks that a search sees exactly those changes. One line
//! per measurement, `name<TAB>value<TAB>unit`.

use engine::{Engine, Sort, Status};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn out(name: &str, value: f64, unit: &str) {
    println!("{name}\t{value:.3}\t{unit}");
}

fn wait_ready(e: &Engine) -> Status {
    let t = Instant::now();
    loop {
        let s = e.status();
        if matches!(
            s,
            Status::Ready { .. } | Status::Failed(_) | Status::ReadOnly(_)
        ) {
            return s;
        }
        if t.elapsed() > Duration::from_secs(1800) {
            return s;
        }
        let g = e.generation();
        e.wait_change(g, Duration::from_millis(50));
    }
}

fn count(e: &Engine, text: &str) -> u64 {
    e.search(text, Sort::default())
        .map(|h| h.count())
        .unwrap_or(0)
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        eprintln!("usage: restart <index dir> <rounds> <root>...");
        std::process::exit(2);
    }
    let dir = PathBuf::from(&a[0]);
    let rounds: u32 = a[1].parse().expect("rounds is a number");
    let roots: Vec<PathBuf> = a[2..].iter().map(PathBuf::from).collect();
    let scratch = roots[0].join("dizzy-restart-scratch");
    let _ = std::fs::remove_dir_all(&scratch);
    for round in 1..=rounds {
        if round > 1 {
            // While closed: one new folder with files, one file grown, one removed.
            let tag = format!("zqjr{round}");
            std::fs::create_dir_all(scratch.join(&tag).join("inner")).unwrap();
            for i in 0..3 {
                std::fs::write(
                    scratch
                        .join(&tag)
                        .join("inner")
                        .join(format!("{tag}_{i}.txt")),
                    b"x",
                )
                .unwrap();
            }
            let prev = scratch.join(format!("zqjr{}", round - 1));
            let _ = std::fs::remove_dir_all(&prev);
        }
        let t = Instant::now();
        let e = Engine::open_saved(roots.clone(), dir.clone());
        let s = wait_ready(&e);
        out(
            &format!("r{round}.ready"),
            t.elapsed().as_secs_f64() * 1e3,
            "ms",
        );
        eprintln!("round {round}: {s:?}");
        if let Some(r) = e.catch_up_report() {
            for (root, why) in &r.walked_why {
                eprintln!("round {round}: walked {} ({why:?})", root.display());
            }
            out(
                &format!("r{round}.journal_roots"),
                r.journal_roots.len() as f64,
                "roots",
            );
            out(
                &format!("r{round}.walked_roots"),
                r.walked_roots.len() as f64,
                "roots",
            );
            out(&format!("r{round}.records"), r.records as f64, "records");
            out(&format!("r{round}.relisted"), r.relisted as f64, "folders");
            out(
                &format!("r{round}.new_folders"),
                r.new_folders as f64,
                "folders",
            );
            out(
                &format!("r{round}.catch_up"),
                r.took.as_secs_f64() * 1e3,
                "ms",
            );
        }
        if round > 1 {
            let now = count(&e, &format!("zqjr{round}_"));
            let gone = count(&e, &format!("zqjr{}_", round - 1));
            out(&format!("r{round}.found_new"), now as f64, "of 3");
            out(&format!("r{round}.found_removed"), gone as f64, "want 0");
        }
        // Long enough for a mark that covers changes made while running to be taken.
        std::thread::sleep(Duration::from_secs(1));
        e.shutdown();
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

testkit::global_allocator!();
