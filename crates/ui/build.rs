//! Embed the program's icon in the Windows exe, so Explorer, the taskbar and Alt+Tab show it.
//! The icon comes from `assets/icon/make_icon.py`. A build that cannot run the resource
//! compiler still succeeds, with a warning, and the exe keeps the default icon.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/dizzy-spell.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon/dizzy-spell.ico");
        if let Err(e) = res.compile() {
            println!("cargo:warning=the exe has no icon: {e}");
        }
    }
}
