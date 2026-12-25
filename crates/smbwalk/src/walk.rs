//! Walking a share for measurements and tests: worker threads that take folders from one stack
//! and list each with a blocking call, as the app's walk does.

use crate::wire::Entry;
use std::io;
use std::sync::{Condvar, Mutex};

/// List `root` and every folder below it with `list`, from `threads` threads at once, giving
/// each folder's path and answer to `each`. A folder that fails is not gone into.
/// Neither may panic: the other threads would wait for its folder without end.
pub fn walk(
    root: &str,
    threads: usize,
    list: &(dyn Fn(&str) -> io::Result<Vec<Entry>> + Sync),
    each: &(dyn Fn(&str, io::Result<Vec<Entry>>) + Sync),
) {
    // Folders to list, and how many threads are listing one.
    let left = Mutex::new((vec![root.to_string()], 0usize));
    let changed = Condvar::new();
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| loop {
                let dir = {
                    let mut g = left.lock().unwrap();
                    loop {
                        if let Some(dir) = g.0.pop() {
                            g.1 += 1;
                            break dir;
                        }
                        if g.1 == 0 {
                            return;
                        }
                        g = changed.wait(g).unwrap();
                    }
                };
                let got = list(&dir);
                let inside: Vec<String> = got
                    .iter()
                    .flatten()
                    .filter(|e| e.descend())
                    .map(|e| match dir.as_str() {
                        "" => e.name.clone(),
                        _ => format!(r"{dir}\{}", e.name),
                    })
                    .collect();
                each(&dir, got);
                let mut g = left.lock().unwrap();
                g.0.extend(inside);
                g.1 -= 1;
                changed.notify_all();
            });
        }
    });
}
