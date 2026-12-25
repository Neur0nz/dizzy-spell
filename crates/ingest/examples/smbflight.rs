//! Walk a share the way the app's walk does on Windows (`ingest::smb`): worker threads list
//! folders through `smbwalk::Servers`, as many in flight as the walk's flight controller allows,
//! a failed listing cutting it as in the walk. For measuring the connection pool and the
//! controller together against a lab server from any system:
//! `smbflight <host> <port> <share> <user> <password>`.
//! `MOST=n`: the most connections (default 4). `FIXED=n`: n connections from the start, each
//! serving the share alone, as before the pool (`ingest::smb` until 2026-12-19). `MAX=n`: the
//! controller's ceiling (default 256, the walk's `remote_threads`). Prints
//! `mode secs folders entries failed busy connections peak_limit` as TSV.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Instant;

fn env(k: &str, d: usize) -> usize {
    std::env::var(k)
        .ok()
        .map_or(d, |v| v.parse().expect("a number"))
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
        move |server: &str| {
            let (domain, user) = user.split_once('\\').unwrap_or(("", &user));
            let mut auth = smbwalk::auth::Ntlm::new(user, domain, &password);
            smbwalk::Conn::connect(server, port, &mut auth, smbwalk::Want::default())
        }
    };
    let servers = smbwalk::Servers::new(Box::new(connect));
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
        match servers.list(&host, &share, dir, most) {
            smbwalk::Listed::Done(got) => got,
            smbwalk::Listed::Unavailable => {
                Err(std::io::Error::new(smbwalk::LOST, "no connection"))
            }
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
    smbwalk::walk(
        "",
        max,
        &|dir| {
            let ticket = flight.enter();
            let got = list(dir);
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
    let secs = t.elapsed().as_secs_f64();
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
        "{mode}\t{secs:.2}\t{}\t{}\t{}\t{}\t{conns}\t{}",
        folders.load(Relaxed),
        entries.load(Relaxed),
        failed.load(Relaxed),
        busy.load(Relaxed),
        flight.peak()
    );
}
