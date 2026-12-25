//! Prints what each decoder makes of the files given, with timings:
//! `cargo run -p dizzy-preview --example dump -- FILE...`
use std::path::Path;
use std::time::Instant;

use dizzy_preview::{archive, doc, hex, kind, pdf, sheet, Kind};

fn main() {
    for arg in std::env::args().skip(1) {
        let p = Path::new(&arg);
        let t = Instant::now();
        println!("== {arg}: {:?}", kind(p));
        match kind(p) {
            Some(Kind::Pdf) => match pdf::Document::open(p) {
                Ok(d) => {
                    let img = d.render(0, 840);
                    println!(
                        "{} pages, page 1 {:?}",
                        d.pages(),
                        img.map(|i| (i.width, i.height))
                    );
                    let t = Instant::now();
                    let text = (0..d.pages()).filter_map(|i| d.text(i).ok());
                    let bytes: usize = text.map(|p| p.text.len()).sum();
                    let took = t.elapsed().as_secs_f64() * 1000.0;
                    println!("{bytes} bytes of text in {took:.2} ms");
                    print!("{}", d.text(0).map(|p| p.text).unwrap_or_default());
                }
                Err(e) => println!("error: {e}"),
            },
            Some(Kind::Sheet) => match sheet::read(p, None, 200, 64) {
                Ok(g) => {
                    println!(
                        "sheets {:?} showing {} rows {}x{} of {}x{}, {} looks, merges {:?}, widths {:?}",
                        g.sheets, g.sheet, g.rows, g.cols, g.total_rows, g.total_cols,
                        g.looks.len(), g.merges, g.widths
                    );
                    for c in g.cells.iter().take(30) {
                        println!(
                            "  {:>3},{:<3} {:?} {:?} {:?}",
                            c.row, c.col, c.text, c.align, g.looks[c.look as usize]
                        );
                    }
                }
                Err(e) => println!("error: {e}"),
            },
            Some(Kind::Doc(f)) => match doc::read(p, f, 4000) {
                Ok(d) => print!("{}", d.plain()),
                Err(e) => println!("error: {e}"),
            },
            Some(Kind::Archive(f)) => match archive::list(p, f, 0, 30) {
                Ok(l) => {
                    println!("total {:?} cut_short {}", l.total, l.cut_short);
                    for e in l.entries {
                        println!(
                            "  {:>10} {:?} {}{}",
                            e.size,
                            e.modified,
                            e.path,
                            if e.dir { "/" } else { "" }
                        );
                    }
                }
                Err(e) => println!("error: {e}"),
            },
            None => match hex::read(p, 0, 4) {
                Ok(w) => w.lines().for_each(|l| println!("{l}")),
                Err(e) => println!("error: {e}"),
            },
        }
        println!("-- {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
    }
}
