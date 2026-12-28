//! The same calls as the page makes, on this machine: `native <entries> <query>...` prints each
//! answer as JSON to compare with the page's, and its best time of five to stderr.

fn main() {
    let mut args = std::env::args().skip(1);
    let n = args
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1_000_000);
    let t = std::time::Instant::now();
    let made = dizzy_web::make(n, 1);
    eprintln!("made {made} in {:?}", t.elapsed());
    for q in args {
        let (mut best, mut len) = (f64::MAX, 0);
        for _ in 0..5 {
            let room = dizzy_web::room(q.len());
            // SAFETY: `room` gave this many bytes, and nothing else uses them.
            unsafe { std::ptr::copy_nonoverlapping(q.as_ptr(), room, q.len()) };
            let t = std::time::Instant::now();
            len = dizzy_web::search(0, 0, 0, 50);
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        // SAFETY: the last answer, `len` bytes of JSON, which stays until the next call.
        let told = unsafe { std::slice::from_raw_parts(dizzy_web::at(), len) };
        eprintln!("{q:24} {best:.2} ms");
        println!("{}", String::from_utf8_lossy(told));
    }
}
