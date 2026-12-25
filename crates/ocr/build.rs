//! Builds Tesseract and Leptonica (vendor/README.md) into the crate. Neither cmake nor any
//! library of the system is needed, only the C++ compiler that Rust's own linker comes with.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let vendor = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor");
    let (tesseract, leptonica) = (vendor.join("tesseract"), vendor.join("leptonica"));
    let shim = Path::new("native/shim.cpp");
    for p in [&tesseract, &leptonica, &PathBuf::from("native")] {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    println!("cargo:rerun-if-changed=build.rs");

    let msvc = env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc";
    let base = || {
        let mut b = cc::Build::new();
        // At the dev profile's level a page takes several times as long, and nobody steps through
        // this code.
        b.opt_level(2).debug(false).warnings(false);
        b.define("NDEBUG", None);
        b.include("native").include(leptonica.join("src"));
        if msvc {
            b.define("_CRT_SECURE_NO_WARNINGS", None)
                .define("_CRT_NONSTDC_NO_DEPRECATE", None)
                .define("_USE_MATH_DEFINES", None)
                .define("NOMINMAX", None)
                .flag("/utf-8")
                // Exceptions, which `cc` leaves off.
                .flag("/EHsc");
        } else {
            // What is never called is left out of the program.
            b.flag("-ffunction-sections").flag("-fdata-sections");
        }
        b
    };

    // The linker looks for what a library needs in those after it: the shim, Tesseract, Leptonica.
    let cpp = || {
        let mut b = base();
        b.cpp(true).std("c++17").define("HAVE_CONFIG_H", None);
        b.include(tesseract.join("include"));
        for dir in dirs(&tesseract.join("src")) {
            b.include(dir);
        }
        b.cpp_link_stdlib(None);
        b
    };
    cpp().file(shim).compile("dizzy_ocr_shim");

    let x86 = env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "x86_64";
    let mut main = cpp();
    for f in files(&tesseract.join("src"), "cpp") {
        let kind = kind(f.file_stem().unwrap().to_str().unwrap());
        if kind == "any" || kind == "neon" && !x86 {
            main.file(f);
            continue;
        }
        // The code for each kind of processor is built for it alone; the program finds out which it
        // runs on (simddetect.cpp).
        let flags: &[&str] = match (kind, msvc) {
            ("fast", true) => &["/fp:fast"],
            ("fast", false) => &["-O3", "-ffast-math"],
            _ if kind == "neon" || !x86 => continue,
            ("avx", true) => &["/arch:AVX"],
            ("avx", false) => &["-mavx"],
            ("avx2", true) => &["/arch:AVX2"],
            ("avx2", false) => &["-mavx2"],
            ("avx512" | "avx512vnni", true) => &["/arch:AVX512"],
            ("avx512", false) => &["-mavx512f"],
            ("avx512vnni", false) => &["-mavx512vnni", "-mavx512vl"],
            // This compiler has no flag for these: only the names that the files look for.
            ("fma", true) => &["/arch:AVX2", "/D__FMA__"],
            ("fma", false) => &["-mfma"],
            ("sse", true) => &["/D__SSE4_1__"],
            ("sse", false) => &["-msse4.1"],
            _ => unreachable!("{kind}"),
        };
        let mut b = cpp();
        flags.iter().for_each(|f| {
            b.flag(f);
        });
        for o in b.file(&f).compile_intermediates() {
            main.object(o);
        }
    }
    main.compile("dizzy_tesseract");

    let mut c = base();
    c.files(files(&leptonica.join("src"), "c"));
    c.define("HAVE_CONFIG_H", None).include("native/leptonica");
    c.compile("dizzy_leptonica");

    link_cpp(msvc);
}

/// What kind of processor a file of Tesseract is for: "any" for most, and "fast" for the one whose
/// sums may be done in another order.
fn kind(file: &str) -> &'static str {
    match file {
        "dotproduct" => "fast",
        "dotproductavx" => "avx",
        "dotproductavx512" => "avx512",
        "dotproductfma" => "fma",
        "dotproductsse" | "intsimdmatrixsse" => "sse",
        "functionsavx2" | "intsimdmatrixavx2" => "avx2",
        "intsimdmatrixavx512vnni" => "avx512vnni",
        "dotproductneon" | "functionsneon" | "intsimdmatrixneon" | "intsimdmatrixi8mm" => "neon",
        _ => "any",
    }
}

/// The C++ library goes into the program, which then runs where there is none, or an older one.
fn link_cpp(msvc: bool) {
    if msvc {
        return;
    }
    let compiler = cc::Build::new().cpp(true).get_compiler();
    let ask = |file: &str| {
        let out = compiler
            .to_command()
            .arg(format!("-print-file-name={file}"))
            .output();
        let at = PathBuf::from(String::from_utf8(out.ok()?.stdout).ok()?.trim());
        at.is_absolute().then_some(at)
    };
    match ask("libstdc++.a") {
        Some(at) => {
            println!(
                "cargo:rustc-link-search=native={}",
                at.parent().unwrap().display()
            );
            println!("cargo:rustc-link-lib=static:-bundle=stdc++");
        }
        None => println!("cargo:rustc-link-lib=stdc++"),
    }
}

fn dirs(of: &Path) -> Vec<PathBuf> {
    let all = fs::read_dir(of).unwrap().map(|e| e.unwrap().path());
    let mut dirs: Vec<PathBuf> = all.filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs
}

fn files(of: &Path, ext: &str) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = [of.to_path_buf()]
        .into_iter()
        .chain(dirs(of))
        .flat_map(|d| fs::read_dir(d).unwrap().map(|e| e.unwrap().path()))
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect();
    all.sort();
    all
}
