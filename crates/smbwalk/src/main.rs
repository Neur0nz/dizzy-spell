//! Walk a share through `Lister`, as the app's walk does, and print what it took:
//! `smbwalk <host> <port> <share> <user> <password> <threads> [dump]`.
//! Each thread lists one folder at a time. User `-` signs in as the user running it, through
//! Windows (Windows only). `SIGN=1` signs and `ENCRYPT=1` encrypts requests even where the
//! server does not require it; `DIALECT=0x0300` offers no dialect above that one. `CONNS=4`
//! shares the threads between four connections. `ROOT=a\\b` walks that folder of the share
//! instead of its top.
//! Prints `threads connections secs folders entries failed cpu_secs` as TSV. With `dump`, writes
//! each entry as `path\tis_dir\tsize\tmodified`, sorted, to that file, to compare with another
//! listing of the same tree.
use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 6 {
        eprintln!("usage: smbwalk <host> <port> <share> <user> <password> <threads> [dump]");
        std::process::exit(2);
    }
    let threads: usize = a[5].parse().expect("a number of threads");
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v == "1");
    let want = smbwalk::Want {
        sign: on("SIGN"),
        encrypt: on("ENCRYPT"),
        max_dialect: std::env::var("DIALECT")
            .ok()
            .map(|d| u16::from_str_radix(d.trim_start_matches("0x"), 16).expect("DIALECT=0x0300"))
            .unwrap_or(0x0311),
    };
    let conns: usize = std::env::var("CONNS").map_or(1, |n| n.parse().expect("CONNS=4"));
    let listers: Vec<smbwalk::Lister> = (0..conns.max(1))
        .map(|i| {
            let mut auth: Box<dyn smbwalk::auth::Auth> = if a[3] == "-" {
                #[cfg(windows)]
                {
                    Box::new(smbwalk::auth::Sspi::new(&a[0]).expect("Windows sign-in"))
                }
                #[cfg(not(windows))]
                panic!("signing in as the current user needs Windows")
            } else {
                let (domain, user) = a[3].split_once('\\').unwrap_or(("", &a[3]));
                Box::new(smbwalk::auth::Ntlm::new(user, domain, &a[4]))
            };
            let c = smbwalk::Conn::open(&a[0], a[1].parse().unwrap(), &a[2], auth.as_mut(), want)
                .expect("sign in");
            if i == 0 {
                eprintln!(
                    "dialect {:#06x}, signing {}, encrypting {}, connections {conns}",
                    c.dialect,
                    c.signing(),
                    c.encrypting(),
                );
            }
            smbwalk::Lister::new(c).expect("a thread")
        })
        .collect();
    let dump = a.get(6).map(|path| (path, Mutex::new(Vec::new())));
    let root = std::env::var("ROOT").unwrap_or_default();
    let next = AtomicUsize::new(0);
    let (folders, entries, failed) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let s = Instant::now();
    let cpu0 = cpu();
    smbwalk::walk(
        &root,
        threads,
        &|dir| listers[next.fetch_add(1, Relaxed) % listers.len()].list(dir),
        &|dir, got| match got {
            Ok(es) => {
                folders.fetch_add(1, Relaxed);
                entries.fetch_add(es.len() as u64, Relaxed);
                if let Some((_, lines)) = &dump {
                    let mut lines = lines.lock().unwrap();
                    for e in es {
                        let sep = if dir.is_empty() { "" } else { "\\" };
                        lines.push(format!(
                            "{dir}{sep}{}\t{}\t{}\t{}",
                            e.name,
                            e.descend(),
                            if e.descend() { 0 } else { e.size },
                            e.modified / 10_000_000
                        ));
                    }
                }
            }
            // The connection is gone, and with it the measurement.
            Err(e) if e.kind() == smbwalk::LOST => {
                eprintln!("walk: {e}");
                std::process::exit(1);
            }
            Err(_) => {
                failed.fetch_add(1, Relaxed);
            }
        },
    );
    println!(
        "{threads}\t{}\t{:.3}\t{}\t{}\t{}\t{:.2}",
        listers.len(),
        s.elapsed().as_secs_f64(),
        folders.load(Relaxed),
        entries.load(Relaxed),
        failed.load(Relaxed),
        cpu() - cpu0
    );
    if let Some((path, lines)) = dump {
        let mut lines = lines.into_inner().unwrap();
        lines.sort();
        let mut f = std::fs::File::create(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }
}

/// This process's CPU seconds, user and kernel.
#[cfg(windows)]
fn cpu() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut t = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: the pseudo-handle of this process and four FILETIMEs it writes.
    if unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) } == 0 {
        return 0.0;
    }
    let secs = |f: &FILETIME| {
        ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) as f64 / 1e7
    };
    secs(&t[2]) + secs(&t[3])
}

/// This process's CPU seconds (Linux; 0 elsewhere).
#[cfg(not(windows))]
fn cpu() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let rest = s.get(s.rfind(')').map_or(0, |i| i + 2)..).unwrap_or("");
    let f: Vec<&str> = rest.split(' ').collect();
    // utime and stime, fields 14 and 15 of the whole line.
    let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) / 100.0
}
