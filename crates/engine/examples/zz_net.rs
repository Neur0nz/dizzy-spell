use engine::*;
use std::time::*;
fn main() {
    let a: Vec<std::path::PathBuf> = std::env::args().skip(1).map(Into::into).collect();
    let (root, store, mode) = (a[0].clone(), a[1].clone(), a[2].display().to_string());
    let e = Engine::saved(vec![root.clone()], store.clone());
    if mode == "choose" {
        e.index_now();
        println!("choose {:?}", e.set_index_folder(Some(&a[3])));
        e.shutdown();
        return;
    }
    let t = Instant::now();
    e.index_now();
    println!(
        "started {:?} {:?} slow={:?} at={:?} n={}",
        t.elapsed(),
        e.status(),
        e.slow_drive(),
        e.index_folder().map(|f| (f.now, f.problem)),
        e.search("", Sort::default()).unwrap().count()
    );
    let stdin = std::io::stdin();
    let mut l = String::new();
    loop {
        l.clear();
        if stdin.read_line(&mut l).unwrap() == 0 || l.trim() == "q" {
            break;
        }
        let t = Instant::now();
        let h = e.search(l.trim(), Sort::default()).unwrap();
        let (n, r) = (h.count(), h.rows(0, 50).len());
        println!(
            "'{}' n={n} rows={r} {:?} status={:?}",
            l.trim(),
            t.elapsed(),
            e.status()
        );
    }
    let t = Instant::now();
    e.shutdown();
    println!("shutdown {:?}", t.elapsed());
}
