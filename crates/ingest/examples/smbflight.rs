//! Walk a share the way the app's walk does on Windows (`ingest::smb`): worker threads list
//! folders through `smbwalk::Servers`, as many in flight as the walk's flight controller allows,
//! a failed listing cutting it as in the walk. For measuring the connection pool and the
//! controller together against a lab server from any system:
//! `smbflight <host> <port> <share> <user> <password>`.
//! `MOST=n`: the most connections (default 4). `FIXED=n`: n connections from the start, each
//! serving the share alone, as before the pool (`ingest::smb` until 2026-12-19). `MAX=n`: the
//! controller's ceiling (default 256, the walk's `remote_threads`). `DIRECT=port`: what our
//! client does not list is listed over one connection to that port, in the place of Windows'
//! client, so that a proxy that drops or holds connections can stand before `<port>` alone.
//! `AGAIN=secs`: walk the share over and over for this long, one controller throughout, to see
//! what hours of listing do to its limit; the counts are of all the walks.
//! `TRACE=file`: every 250 ms, `secs folders/s limit in_flight base_ms last_ms`. Prints
//! `mode secs folders entries failed busy connections peak_limit fell_back` as TSV.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Instant;

fn env(k: &str, d: usize) -> usize {
    std::env::var(k)
        .ok()
        .map_or(d, |v| v.parse().expect("a number"))
}

fn connect_to(
    server: &str,
    port: u16,
    user: &str,
    password: &str,
) -> std::io::Result<smbwalk::Conn> {
    let (domain, user) = user.split_once('\\').unwrap_or(("", user));
    let mut auth = smbwalk::auth::Ntlm::new(user, domain, password);
    smbwalk::Conn::connect(server, port, &mut auth, smbwalk::Want::default())
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 5 {
        eprintln!("usage: smbflight <host> <port> <share> <user> <password>");
        std::process::exit(2);
    }
    let (host, port, share) = (a[0].clone(), a[1].parse::<u16>().unwrap(), a[2].clone());
    let (user, password) = (a[3].clone(), a[4].clone());
    let most = env("MOST", 4);
    let fixed = env("FIXED", 0);
    let max = env("MAX", 256);
    let connect = {
        let (user, password) = (user.clone(), password.clone());
        move |server: &str| connect_to(server, port, &user, &password)
    };
    let servers = smbwalk::Servers::new(Box::new(connect));
    let fallback = std::env::var("DIRECT").ok().map(|p| {
        let direct: u16 = p.parse().expect("a port");
        let connect = move |server: &str| connect_to(server, direct, &a[3], &a[4]);
        smbwalk::Servers::new(Box::new(connect))
    });
    let fell = AtomicU64::new(0);
    let listers: Vec<smbwalk::Lister> = (0..fixed)
        .map(|_| {
            let (domain, u) = user.split_once('\\').unwrap_or(("", &user));
            let mut auth = smbwalk::auth::Ntlm::new(u, domain, &password);
            let c = smbwalk::Conn::open(&host, port, &share, &mut auth, smbwalk::Want::default())
                .expect("sign in");
            smbwalk::Lister::new(c).expect("a thread")
        })
        .collect();
    let next = AtomicUsize::new(0);
    let list = |dir: &str| -> std::io::Result<Vec<smbwalk::wire::Entry>> {
        if fixed > 0 {
            let k = next.fetch_add(1, Relaxed) % listers.len();
            return listers[k].list(dir);
        }
        let lost = || Err(std::io::Error::new(smbwalk::LOST, "no connection"));
        let got = match servers.list(&host, &share, dir, most) {
            smbwalk::Listed::Done(got) => got,
            smbwalk::Listed::Unavailable => lost(),
        };
        match (&got, &fallback) {
            (Err(e), Some(other)) if e.kind() != smbwalk::BUSY => {
                fell.fetch_add(1, Relaxed);
                match other.list(&host, &share, dir, 1) {
                    smbwalk::Listed::Done(got) => got,
                    smbwalk::Listed::Unavailable => lost(),
                }
            }
            _ => got,
        }
    };
    let flight = Arc::new(ingest::Flight::new(ingest::START, 1, max));
    let (folders, entries, failed, busy) = (
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    );
    let t = Instant::now();
    let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = Arc::new(AtomicU64::new(0));
    let tracer = std::env::var("TRACE").ok().map(|p| {
        let (flight, over, done) = (flight.clone(), over.clone(), done.clone());
        std::thread::spawn(move || {
            use std::io::Write;
            let mut f = std::fs::File::create(p).unwrap();
            let mut last = 0;
            while !over.load(Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let (n, d) = (flight.now(), done.load(Relaxed));
                writeln!(
                    f,
                    "{:.2}\t{}\t{}\t{}\t{:.1}\t{:.1}",
                    t.elapsed().as_secs_f64(),
                    (d - last) * 4,
                    n.limit,
                    n.in_flight,
                    n.base.map_or(0.0, |b| b.as_secs_f64() * 1e3),
                    n.last.map_or(0.0, |b| b.as_secs_f64() * 1e3)
                )
                .unwrap();
                last = d;
            }
        })
    });
    let again = std::time::Duration::from_secs(env("AGAIN", 0) as u64);
    loop {
        smbwalk::walk(
            "",
            max,
            &|dir| {
                let ticket = flight.enter();
                let got = list(dir);
                done.fetch_add(1, Relaxed);
                // As the walk: a busy answer cuts to what the server took, another failure
                // counts against the round.
                match &got {
                    Err(e) if e.kind() == smbwalk::BUSY => ticket.refused(),
                    _ => {
                        let _ = ticket.end(got.is_err());
                    }
                }
                got
            },
            &|_, got| match got {
                Ok(es) => {
                    folders.fetch_add(1, Relaxed);
                    entries.fetch_add(es.len() as u64, Relaxed);
                }
                Err(e) => {
                    failed.fetch_add(1, Relaxed);
                    if e.kind() == smbwalk::BUSY {
                        busy.fetch_add(1, Relaxed);
                    }
                }
            },
        );
        if t.elapsed() >= again {
            break;
        }
    }
    let secs = t.elapsed().as_secs_f64();
    over.store(true, Relaxed);
    if let Some(t) = tracer {
        t.join().unwrap();
    }
    let conns = if fixed > 0 {
        fixed
    } else {
        servers.connections(&host)
    };
    let mode = if fixed > 0 {
        format!("fixed{fixed}")
    } else {
        format!("pool{most}")
    };
    println!(
        "{mode}\t{secs:.2}\t{}\t{}\t{}\t{}\t{conns}\t{}\t{}",
        folders.load(Relaxed),
        entries.load(Relaxed),
        failed.load(Relaxed),
        busy.load(Relaxed),
        flight.peak(),
        fell.load(Relaxed)
    );
}
