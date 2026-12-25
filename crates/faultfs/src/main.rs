//! The faultfs command: mount a directory through faults by hand, or time reads.
//!
//! ```text
//! faultfs mount <source dir> <mount point> [--rules FILE] [--rule 'RULE']...
//!         [--device SPEC] [--threads N] [--read-only] [--no-direct-io]
//! faultfs bench <file> [--threads N] [--reads N] [--block N] [--direct]
//! ```
//!
//! `mount` stays in the foreground until Ctrl-C, SIGTERM or an outside `umount`, and unmounts
//! when it stops. SIGHUP reads the rules file again. `--device` puts a slow disk under the
//! reads, as `DISK_MODEL` does for the benches: `sata-ssd`, `hdd`, `nas,lat_us=1000`,
//! `qd=32,lat_us=200` (docs/perf/device-model.md).
//!
//! `bench` reads random aligned blocks of a file (default 4 KiB, 20000 reads) from N threads
//! (default 1) and prints the latency percentiles and reads per second: run it on the source
//! file and on the same file through a mount to see what the mount adds. `--direct` opens
//! with O_DIRECT (for a file not on a faultfs mount, to read past the page cache).
//!
//! See docs/perf/faultfs.md.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("faultfs runs on Linux only (it needs FUSE)");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let r = match a.first().map(String::as_str) {
        Some("mount") => linux::mount(&a[1..]),
        Some("bench") => linux::bench(&a[1..]),
        _ => Err(
            "usage: faultfs mount <source> <mount point> [options] | bench <file> [options]".into(),
        ),
    };
    if let Err(e) = r {
        eprintln!("faultfs: {e}");
        std::process::exit(2);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use faultfs::{rules::number, DeviceSpec, Mount, Options, Rule};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn value<'a>(
        it: &mut impl Iterator<Item = &'a String>,
        flag: &str,
    ) -> Result<&'a String, String> {
        it.next().ok_or_else(|| format!("{flag} needs a value"))
    }

    fn load_rules(file: Option<&Path>, inline: &[String]) -> Result<Vec<Rule>, String> {
        let mut rules = Vec::new();
        if let Some(f) = file {
            let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
            rules.extend(Rule::parse_all(&text).map_err(|e| format!("{}: {e}", f.display()))?);
        }
        for r in inline {
            rules.extend(Rule::parse(r)?);
        }
        Ok(rules)
    }

    fn mounted(point: &Path) -> bool {
        oskit::mounts::read().is_ok_and(|all| all.iter().any(|m| m.point == point))
    }

    pub fn mount(a: &[String]) -> Result<(), String> {
        let (Some(source), Some(point)) = (a.first(), a.get(1)) else {
            return Err("usage: faultfs mount <source> <mount point> [options]".into());
        };
        let mut opt = Options::default();
        let mut rules_file: Option<PathBuf> = None;
        let mut inline = Vec::new();
        let mut it = a[2..].iter();
        while let Some(f) = it.next() {
            match f.as_str() {
                "--rules" => rules_file = Some(PathBuf::from(value(&mut it, f)?)),
                "--rule" => inline.push(value(&mut it, f)?.clone()),
                "--device" => opt.device = Some(DeviceSpec::parse(value(&mut it, f)?)?),
                "--threads" => opt.threads = number(value(&mut it, f)?)? as usize,
                "--read-only" => opt.read_only = true,
                "--no-direct-io" => opt.direct_io = false,
                _ => return Err(format!("unknown option {f}")),
            }
        }
        opt.rules = load_rules(rules_file.as_deref(), &inline)?;
        let n = opt.rules.len();
        let device = opt.device.map_or("none".into(), |d| d.to_string());
        // Block the stop signals in every thread, the FUSE ones included, and take them here.
        // SAFETY: a set built with sigemptyset/sigaddset, passed by pointer for the call.
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigemptyset(&mut set);
            for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                libc::sigaddset(&mut set, s);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        let point = std::fs::canonicalize(point).map_err(|e| format!("{point}: {e}"))?;
        let m = Mount::at(Path::new(source), &point, opt).map_err(|e| format!("mount: {e}"))?;
        eprintln!(
            "faultfs: {} on {} with {n} rules, device {device}; Ctrl-C unmounts",
            source,
            point.display(),
        );
        // An outside umount ends the session: notice it and stop.
        let watched = point.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            if !mounted(&watched) {
                // SAFETY: raising a blocked signal at our own process; sigwait takes it.
                unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
                return;
            }
        });
        loop {
            let mut sig = 0;
            // SAFETY: `set` lives across the call and `sig` is a valid out pointer.
            unsafe { libc::sigwait(&set, &mut sig) };
            if sig == libc::SIGHUP {
                match load_rules(rules_file.as_deref(), &inline) {
                    Ok(r) => {
                        eprintln!("faultfs: {} rules", r.len());
                        m.set_rules(r);
                    }
                    Err(e) => eprintln!("faultfs: rules not changed: {e}"),
                }
                continue;
            }
            break;
        }
        eprintln!("faultfs: {:?}", m.stats());
        for r in m.rules() {
            eprintln!(
                "faultfs: rule {}@{}-{} {:?} covered {} reads",
                r.file,
                r.start,
                r.end,
                r.fault,
                r.seen()
            );
        }
        drop(m);
        Ok(())
    }

    pub fn bench(a: &[String]) -> Result<(), String> {
        let Some(file) = a.first() else {
            return Err(
                "usage: faultfs bench <file> [--threads N] [--reads N] [--block N] [--direct]"
                    .into(),
            );
        };
        let (mut threads, mut reads, mut block, mut direct) =
            (1usize, 20_000usize, 4096usize, false);
        let mut it = a[1..].iter();
        while let Some(f) = it.next() {
            match f.as_str() {
                "--threads" => threads = number(value(&mut it, f)?)? as usize,
                "--reads" => reads = number(value(&mut it, f)?)? as usize,
                "--block" => block = number(value(&mut it, f)?)? as usize,
                "--direct" => direct = true,
                _ => return Err(format!("unknown option {f}")),
            }
        }
        let len = std::fs::metadata(file).map_err(|e| e.to_string())?.len();
        let blocks = len / block as u64;
        if blocks == 0 {
            return Err("the file is smaller than one block".into());
        }
        let per = reads.div_ceil(threads);
        let t0 = Instant::now();
        let hs: Vec<_> = (0..threads)
            .map(|k| {
                let file = file.clone();
                std::thread::spawn(move || -> Result<Vec<u64>, String> {
                    use std::os::unix::fs::{FileExt, OpenOptionsExt};
                    let mut o = std::fs::OpenOptions::new();
                    o.read(true);
                    if direct {
                        o.custom_flags(libc::O_DIRECT);
                    }
                    let f = o.open(&file).map_err(|e| e.to_string())?;
                    // An aligned buffer for O_DIRECT.
                    let mut raw = vec![0u8; block * 2];
                    let skip = (4096 - raw.as_ptr() as usize % 4096) % 4096;
                    let buf = &mut raw[skip..skip + block];
                    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (k as u64 + 1);
                    let mut ns = Vec::with_capacity(per);
                    for _ in 0..per {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        let at = (x % blocks) * block as u64;
                        let t = Instant::now();
                        f.read_exact_at(buf, at).map_err(|e| e.to_string())?;
                        ns.push(t.elapsed().as_nanos() as u64);
                    }
                    Ok(ns)
                })
            })
            .collect();
        let mut all = Vec::with_capacity(per * threads);
        for h in hs {
            all.extend(h.join().map_err(|_| "a reader panicked")??);
        }
        let wall = t0.elapsed();
        all.sort_unstable();
        let pct = |p: f64| all[((all.len() - 1) as f64 * p) as usize] as f64 / 1e3;
        println!(
            "file\t{file}\tthreads\t{threads}\treads\t{}\tblock\t{block}\tdirect\t{direct}",
            all.len()
        );
        println!(
            "us\tp50\t{:.1}\tp90\t{:.1}\tp99\t{:.1}\tmax\t{:.1}",
            pct(0.5),
            pct(0.9),
            pct(0.99),
            pct(1.0)
        );
        println!(
            "rate\t{:.0}\treads_per_s\t{:.1}\tMB_per_s",
            all.len() as f64 / wall.as_secs_f64(),
            (all.len() * block) as f64 / wall.as_secs_f64() / 1e6
        );
        Ok(())
    }
}
