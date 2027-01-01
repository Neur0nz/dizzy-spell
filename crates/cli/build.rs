//! How Windows loads `dizzy`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    run_from_memory();
}

/// As the window's build script does: have Windows copy the program into memory (its page file) before it runs it from a share or
/// a USB stick. It reads a program's pages as they are needed, and one it cannot read, because
/// the share dropped or the stick was pulled, ends the program.
fn run_from_memory() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for from in ["NET", "CD"] {
            println!("cargo:rustc-link-arg-bins=/SWAPRUN:{from}");
        }
    }
}
