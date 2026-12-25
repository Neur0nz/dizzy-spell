//! The engine without the window, for Java: `Headless.java` declares these native methods,
//! and the system file picker's provider (`SearchProvider.java`) calls them on its binder
//! threads, and the catch-up job (`CatchUpJob.java`) on a thread of its own. The searching,
//! the catch-up, and which engine does each, are `appcore::headless`.
//!
//! Android may start the process for the provider alone, with no activity and so no
//! `android_main`: `init` does what `android_main` does before its window starts (the log,
//! the folders), once, whichever comes first.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use jni::objects::{JClass, JObject, JObjectArray, JString};
use jni::EnvUnowned;

/// The most matches one search hands the picker: more than anyone scrolls through there,
/// and few enough that the provider checks each file in a moment.
const MOST: usize = 500;

/// `Headless.init(String filesDir)`: the app's private folder, `Context.getFilesDir()`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_Headless_init<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    files_dir: JString<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let private = PathBuf::from(files_dir.try_to_string(env)?);
        crate::logger();
        crate::folders(&private);
        Ok(())
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `Headless.search(String query, int limit)`: the paths of the first matches, in the window's
/// default order; none when there is no index to search or the query does not parse (logged).
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_Headless_search<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    query: JString<'caller>,
    limit: jni::sys::jint,
) -> JObjectArray<'caller, JString<'caller>> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let query = query.try_to_string(env)?;
        let paths = search(&query, usize::try_from(limit).unwrap_or(0).min(MOST));
        let out = JObjectArray::<JString>::new(env, paths.len(), JString::null())?;
        for (i, p) in paths.iter().enumerate() {
            let s = env.new_string(p)?;
            out.set_element(env, i, &s)?;
            // Local references are few per native call: let each go once it is in the array.
            env.delete_local_ref(s);
        }
        Ok(out)
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// How long the job waits for the watcher's fresh mark to reach the writer before it saves
/// (`Engine::catch_up_once`).
const MARK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// `Headless.catchUp(Context context)`: bring the saved index up to date with the disk, from
/// MediaStore's change counter and never by walking, save it and let it go; blocks until
/// saved. What happened, for the log: how many changes, or why it did nothing.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_Headless_catchUp<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    context: JObject<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<_> {
        // Once per process; the window's start does the same with the activity.
        if let Err(e) = crate::media::install(env, &context) {
            log::warn!("catch-up job: MediaStore is off ({e}); not walking in the background");
            return env.new_string(format!("MediaStore is off: {e}"));
        }
        let said = catch_up();
        log::info!("catch-up job: {said}");
        env.new_string(said)
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

fn catch_up() -> String {
    let Some(dir) = engine::default_index_dir() else {
        return "no folder for the index (init not called?)".into();
    };
    let started = std::time::Instant::now();
    match appcore::headless::catch_up(&dir, &[], MARK_WAIT) {
        Ok(r) => format!("{r:?} in {} ms", started.elapsed().as_millis()),
        Err(why) => format!("skipped: {why:?}"),
    }
}

/// `Headless.stopJob()`: the system wants the job's time back; it saves what it applied.
/// Returns at once: called on Android's main thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_Headless_stopJob<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
) {
    // Through `with_env` like the others, so that a panic cannot unwind into Java.
    env.with_env(|_| -> jni::errors::Result<()> {
        appcore::headless::stop_job();
        Ok(())
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

fn search(query: &str, limit: usize) -> Vec<String> {
    let Some(dir) = engine::default_index_dir() else {
        log::error!("picker search: no folder for the index (init not called?)");
        return Vec::new();
    };
    let started = std::time::Instant::now();
    let rows = match appcore::headless::search(&dir, &[], query, limit) {
        Ok(rows) => rows,
        Err(e) => {
            log::info!("picker search: {e}");
            return Vec::new();
        }
    };
    release_when_idle();
    log::info!(
        "picker search: {} matches in {} ms",
        rows.len(),
        started.elapsed().as_millis()
    );
    // A name that is not valid Unicode cannot cross to Java as a String; such files are rare
    // on shared storage, and the picker could not name them either.
    rows.into_iter()
        .filter_map(|r| r.path.to_str().map(str::to_owned))
        .collect()
}

/// Let the engine opened for the picker go once searches stop (`appcore::headless::IDLE`),
/// from a thread that runs only while one is held.
fn release_when_idle() {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if !appcore::headless::holds_own() || RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = std::thread::Builder::new()
        .name("dizzy-picker-idle".into())
        .spawn(|| {
            loop {
                std::thread::sleep(appcore::headless::IDLE / 4);
                if !appcore::headless::release_idle(appcore::headless::IDLE) {
                    break;
                }
            }
            log::info!(
                "picker search: index let go after {:?} unused",
                appcore::headless::IDLE
            );
            RUNNING.store(false, Ordering::Release);
            // A search that opened the save again after the last check found this thread
            // still running and started none: start one for it.
            if appcore::headless::holds_own() {
                release_when_idle();
            }
        });
    if started.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}
