//! A TCP proxy that makes a server on this machine behave as one across a slower link, to
//! measure listing a share as if it were a NAS:
//! `delay <listen addr:port> <target addr:port> <rtt_ms> [jitter_ms] [mbit_s]`.
//! Each chunk is held for half a round trip each way, plus up to `jitter_ms` more at random,
//! and leaves no sooner than a link of `mbit_s` (0 or absent: unlimited) could carry it. Order
//! is kept, and pipelined requests overlap as on a real link. Threads, not Python's asyncio:
//! a Python proxy held a loopback walk to half its speed at 0 ms, so it measured itself.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Link {
    half: Duration,
    jitter_us: u64,
    /// Bytes a second; 0 for unlimited.
    rate: u64,
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        eprintln!(
            "usage: delay <listen addr:port> <target addr:port> <rtt_ms> [jitter_ms] [mbit_s]"
        );
        std::process::exit(2);
    }
    let ms = |i: usize| {
        a.get(i)
            .map_or(0.0, |v| v.parse::<f64>().expect("a number"))
    };
    let link = Link {
        half: Duration::from_secs_f64(ms(2) / 2000.0),
        jitter_us: (ms(3) * 1000.0) as u64,
        rate: (ms(4) * 1e6 / 8.0) as u64,
    };
    let l = TcpListener::bind(&a[0]).expect("listen");
    for client in l.incoming().flatten() {
        let target = a[1].clone();
        std::thread::spawn(move || {
            let Ok(server) = TcpStream::connect(&target) else {
                return;
            };
            let _ = client.set_nodelay(true);
            let _ = server.set_nodelay(true);
            let (c2, s2) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            std::thread::spawn(move || pipe(client, server, link, 1));
            pipe(s2, c2, link, 2);
        });
    }
}

/// Copy `from` to `to` through the link, until either side closes.
fn pipe(mut from: TcpStream, mut to: TcpStream, link: Link, seed: u64) {
    let (tx, rx) = channel::<(Instant, Vec<u8>)>();
    let writer = std::thread::spawn(move || {
        for (due, data) in rx {
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            }
            if to.write_all(&data).is_err() {
                break;
            }
        }
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
    let mut buf = vec![0u8; 1 << 20];
    let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut link_free = Instant::now();
    let mut last_due = Instant::now();
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let now = Instant::now();
        if link.rate > 0 {
            link_free = link_free.max(now) + Duration::from_secs_f64(n as f64 / link.rate as f64);
        } else {
            link_free = now;
        }
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let jitter = Duration::from_micros(if link.jitter_us > 0 {
            rng % link.jitter_us
        } else {
            0
        });
        // A later chunk never overtakes an earlier one: TCP keeps order.
        last_due = last_due.max(link_free + link.half + jitter);
        if tx.send((last_due, buf[..n].to_vec())).is_err() {
            break;
        }
    }
    drop(tx);
    let _ = writer.join();
}
