//! Dizzy Spell on Android: the activity (`app/`, `MainActivity`) loads this library and calls
//! `android_main` on a thread of its own, which runs the same window as the desktop app.
//!
//! Before the window starts, `android_main` points the desktop's folders at the app's: the
//! settings and the index go to the app's private storage, and the home folder, which is
//! what a first run indexes, is the phone's shared storage (`/storage/emulated/0`). What the
//! window asks of the system (open a file, pick a folder) goes to the activity over JNI
//! (`activity.rs`).
//!
//! The system file picker's provider (`SearchProvider.java`) searches the index with no window
//! at all, through `headless.rs`; it may be the first, or the only, part of the app to run in
//! the process.

#[cfg(target_os = "android")]
mod a11y;
#[cfg(target_os = "android")]
mod activity;
#[cfg(target_os = "android")]
mod headless;
#[cfg(target_os = "android")]
pub mod media;

#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    logger();
    let private = app
        .internal_data_path()
        .unwrap_or_else(|| "/data/local/tmp".into());
    folders(&private);
    dizzy_ui::system::set_android(activity::hooks());
    if iced_winit::ANDROID_APP.set(app.clone()).is_err() {
        log::warn!("android_main ran twice in one process");
    }
    activity::set(app);
    a11y::start();
    // Catch-up and live changes from MediaStore (`ingest::MediaStore`), before the engine
    // starts its watcher.
    activity::install_media();
    winit::platform::android::set_night_mode(activity::night);
    // The system's start screen stays until the window has drawn.
    let _ = iced_winit::FIRST_FRAME.set(activity::drawn);
    // Without access to the files there is next to nothing to index: keep that index in
    // memory only, so that the run after access is allowed (the activity starts the app
    // again then) walks the files afresh rather than catching up an empty save.
    if !dizzy_ui::system::files_allowed() {
        log::info!("no access to the files yet: the index is not saved this run");
        std::env::set_var("DIZZY_NO_SAVE", "1");
    }
    if let Err(e) = dizzy_ui::main() {
        log::error!("the window stopped: {e}");
    }
}

/// `MainActivity.backGesture`: a step of Android's predictive back gesture, which the preview
/// page follows (`dizzy_ui::backswipe`). Called on the activity's main thread; it only queues
/// the step for the window.
#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MainActivity_backGesture(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    phase: i32,
    progress: f32,
    edge: i32,
) {
    dizzy_ui::backswipe::from_activity(phase, progress, edge);
}

/// `MainActivity.keyboardHeight`: how much of the window's bottom the soft keyboard covers,
/// in dp, 0 once it is gone. The window lays its page out above it (`dizzy_ui::softkeys`).
/// Called on the activity's main thread; it only queues the height for the window.
#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MainActivity_keyboardHeight(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    height: f32,
) {
    dizzy_ui::softkeys::from_activity(height);
}

/// `Memory.onTrimMemory` (app/), from the UI being hidden on: hand the allocator's freed
/// memory back to the system before the process is frozen (10 s after it leaves the screen),
/// since a frozen process frees nothing and its memory counts against the app's limit. On a
/// thread of its own, off the activity's main thread.
#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_Memory_trimMemory(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    level: i32,
) {
    log::info!("trimming memory (level {level})");
    let _ = std::thread::Builder::new()
        .name("dizzy-trim-now".into())
        .spawn(engine::trim_allocator);
}

#[cfg(target_os = "android")]
fn logger() {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("dizzy-spell"),
    );
}

/// The desktop's folders, as the app's storage on the phone: `private` is the app's private
/// folder (`Context.getFilesDir`, which android-activity calls the internal data path).
///
/// Once per process, by whichever starts first, the window (`android_main`) or the picker's
/// provider (`headless`), so that neither changes the environment while the other's threads
/// read it.
#[cfg(target_os = "android")]
fn folders(private: &std::path::Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Set before any thread of the engine's (the indexer, the watcher, the workers) runs
        // and reads them. Java's threads and android-activity's run already: setenv races
        // only with a getenv on one of those at the same moment, and none of them is known to
        // call it this early in the app's start.
        std::env::set_var("HOME", SHARED_STORAGE);
        std::env::set_var("XDG_CONFIG_HOME", private.join("config"));
        std::env::set_var("XDG_DATA_HOME", private.join("data"));
        std::env::set_var("XDG_CACHE_HOME", private.join("cache"));
        std::env::set_var("TMPDIR", private.join("cache"));
        let _ = std::fs::create_dir_all(private.join("cache"));
        log::info!("settings and index under {}", private.display());
    });
}

/// The phone's shared storage as apps see it: Downloads, DCIM, Documents and the rest.
#[cfg(target_os = "android")]
const SHARED_STORAGE: &str = "/storage/emulated/0";
