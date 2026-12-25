//! Walk a tree with FindFirstFileExW + FindExInfoBasic, with and without
//! FIND_FIRST_EX_LARGE_FETCH, to measure what larger listing buffers save on a share:
//! `cargo run --release -p ingest --example findwalk -- <root> [threads...] [large|small]`.
//! Prints `threads large secs entries dirs` as TSV. Reparse points are not followed.
#[cfg(windows)]
fn main() {
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Condvar, Mutex};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::*;

    let mut args = std::env::args().skip(1);
    let root = args.next().expect("a root");
    let mut threads = Vec::new();
    let mut modes = vec![false, true];
    for a in args {
        match a.as_str() {
            "large" => modes = vec![true],
            "small" => modes = vec![false],
            t => threads.push(t.parse::<usize>().expect("a thread count")),
        }
    }
    if threads.is_empty() {
        threads.push(64);
    }
    let root: Vec<u16> = std::ffi::OsStr::new(root.trim_end_matches('\\'))
        .encode_wide()
        .collect();

    // Work queue: folders to list, and how many are being listed.
    struct Q {
        todo: Vec<Vec<u16>>,
        busy: usize,
    }
    println!("threads\tlarge\tsecs\tentries\tdirs");
    for &large in &modes {
        for &t in &threads {
            let q = Mutex::new(Q {
                todo: vec![root.clone()],
                busy: 0,
            });
            let cv = Condvar::new();
            let s = Instant::now();
            let (entries, dirs) = std::thread::scope(|sc| {
                let hs: Vec<_> = (0..t)
                    .map(|_| {
                        sc.spawn(|| {
                            let (mut entries, mut dirs) = (0u64, 0u64);
                            loop {
                                let dir = {
                                    let mut g = q.lock().unwrap();
                                    loop {
                                        if let Some(d) = g.todo.pop() {
                                            g.busy += 1;
                                            break Some(d);
                                        }
                                        if g.busy == 0 {
                                            break None;
                                        }
                                        g = cv.wait(g).unwrap();
                                    }
                                };
                                let Some(dir) = dir else {
                                    cv.notify_all();
                                    return (entries, dirs);
                                };
                                dirs += 1;
                                let mut pat = dir.clone();
                                pat.extend("\\*".encode_utf16());
                                pat.push(0);
                                let mut found = Vec::new();
                                unsafe {
                                    let mut fd: WIN32_FIND_DATAW = std::mem::zeroed();
                                    let h = FindFirstFileExW(
                                        pat.as_ptr(),
                                        FindExInfoBasic,
                                        &mut fd as *mut _ as *mut _,
                                        FindExSearchNameMatch,
                                        std::ptr::null(),
                                        if large { FIND_FIRST_EX_LARGE_FETCH } else { 0 },
                                    );
                                    if h != INVALID_HANDLE_VALUE {
                                        loop {
                                            let n = fd
                                                .cFileName
                                                .iter()
                                                .position(|&c| c == 0)
                                                .unwrap_or(260);
                                            let name = &fd.cFileName[..n];
                                            if name != [46] && name != [46, 46] {
                                                entries += 1;
                                                if fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY
                                                    != 0
                                                    && fd.dwFileAttributes
                                                        & FILE_ATTRIBUTE_REPARSE_POINT
                                                        == 0
                                                {
                                                    let mut p = dir.clone();
                                                    p.push(b'\\' as u16);
                                                    p.extend_from_slice(name);
                                                    found.push(p);
                                                }
                                            }
                                            if FindNextFileW(h, &mut fd) == 0 {
                                                break;
                                            }
                                        }
                                        FindClose(h);
                                    }
                                }
                                let mut g = q.lock().unwrap();
                                g.busy -= 1;
                                let more = !found.is_empty();
                                g.todo.extend(found);
                                drop(g);
                                if more {
                                    cv.notify_all();
                                } else {
                                    cv.notify_one();
                                }
                            }
                        })
                    })
                    .collect();
                hs.into_iter()
                    .map(|h| h.join().unwrap())
                    .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
            });
            println!(
                "{t}\t{large}\t{:.3}\t{entries}\t{dirs}",
                s.elapsed().as_secs_f64()
            );
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("findwalk is Windows-only");
}
