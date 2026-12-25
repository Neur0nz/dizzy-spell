//! MediaStore for the watcher's catch-up (`ingest::MediaStore`), over JNI through the app's
//! `MediaChanges` class: the volume a path is on, its version and change counter, the rows
//! changed since a counter, a census of rows per folder, and a `ContentObserver` that says
//! when anything changed.
//!
//! Every call is made from the watcher's or catch-up's thread, never the window's, and takes
//! a page of rows per JNI call, so that no call holds more than a page of local references
//! or Java memory. Install it (`install`) with any `Context` of the app: the activity, or a
//! job's service when the index runs without the window.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ingest::{MediaError, MediaRow, MediaStore};
use jni::objects::{JClass, JLongArray, JObject};
use jni::refs::Global;
use jni::strings::JNIStr;
use jni::{jni_sig, jni_str, JValue, JValueOwned, JavaVM};

use crate::activity::text;

type Wake = Arc<dyn Fn() + Send + Sync>;

/// What to wake when MediaStore says something changed (`MediaChanges.nativeChanged`): each
/// watcher that asked, while it runs (it holds the other end).
static WAKE: Mutex<Vec<std::sync::Weak<dyn Fn() + Send + Sync>>> = Mutex::new(Vec::new());

/// Called by `MediaChanges`'s observer, on its own thread, whenever MediaStore's files change.
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MediaChanges_nativeChanged(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    let live: Vec<Wake> = WAKE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .collect();
    for w in live {
        w();
    }
}

/// MediaStore through `MediaChanges`'s static methods.
struct Jni {
    vm: JavaVM,
    context: Global<JObject<'static>>,
    class: Global<JClass<'static>>,
}

/// Register MediaStore for catch-up, with `context` (any `Context` of the app). Once per
/// process; later calls do nothing. Call before the engine starts its watcher.
pub fn install(env: &mut jni::Env, context: &JObject) -> Result<(), String> {
    // A thread Rust started finds only the system's classes: ask the app's class loader.
    let loader = env
        .call_method(
            context,
            jni_str!("getClassLoader"),
            jni_sig!(() -> java.lang.ClassLoader),
            &[],
        )
        .and_then(|v| v.l())
        .map_err(|e| format!("class loader: {e}"))?;
    let name = env
        .new_string("io.github.neur0nz.dizzyspell.MediaChanges")
        .map_err(|e| e.to_string())?;
    let class = env
        .call_method(
            &loader,
            jni_str!("loadClass"),
            jni_sig!((name: JString) -> java.lang.Class),
            &[JValue::Object(&name)],
        )
        .and_then(|v| v.l())
        .map_err(|e| format!("MediaChanges: {e}"))?;
    let class = env.as_cast::<JClass>(&class).map_err(|e| e.to_string())?;
    // The application's context outlives any activity or service that gave it.
    let app = env
        .call_method(
            context,
            jni_str!("getApplicationContext"),
            jni_sig!(() -> android.content.Context),
            &[],
        )
        .and_then(|v| v.l())
        .map_err(|e| format!("application context: {e}"))?;
    let context = if app.is_null() { context } else { &app };
    let jni = Jni {
        vm: env.get_java_vm().map_err(|e| e.to_string())?,
        context: env.new_global_ref(context).map_err(|e| e.to_string())?,
        class: env.new_global_ref(&*class).map_err(|e| e.to_string())?,
    };
    if !ingest::set_media_store(Arc::new(jni)) {
        log::info!("MediaStore was registered already");
    }
    Ok(())
}

type Sig = jni::signature::MethodSignature<'static, 'static>;

impl Jni {
    fn with<T>(
        &self,
        f: impl FnOnce(&mut jni::Env) -> jni::errors::Result<T>,
    ) -> Result<T, String> {
        self.vm.attach_current_thread(f).map_err(|e| e.to_string())
    }

    /// Call the static method `name(Context, String, long...)` of `MediaChanges`; `read` takes
    /// its answer.
    fn call<T>(
        &self,
        name: &'static JNIStr,
        sig: Sig,
        arg: &str,
        numbers: &[i64],
        read: impl FnOnce(&mut jni::Env, JValueOwned) -> jni::errors::Result<T>,
    ) -> Result<T, String> {
        self.with(|env| {
            let arg = env.new_string(arg)?;
            let mut args = vec![JValue::Object(&self.context), JValue::Object(&arg)];
            args.extend(numbers.iter().map(|&n| JValue::Long(n)));
            let got = env.call_static_method(&*self.class, name, sig, &args)?;
            read(env, got)
        })
    }

    /// A static `String name(Context, String)` of `MediaChanges`; `None` for null.
    fn string_of(&self, name: &'static JNIStr, arg: &str) -> Option<String> {
        let sig = jni_sig!((c: android.content.Context, a: JString) -> JString);
        self.call(name, sig, arg, &[], |env, got| text(env, &got.l()?))
            .unwrap_or_else(|e| {
                log::warn!("MediaStore: {e}");
                None
            })
    }

    /// Every row of `name(Context, String volume, long...)`, which answers a page at a time:
    /// the rows whose id is over its last number, in id order, each of `N` fields, the id
    /// first. No rows are the end; null, that the query failed. `each` says whether to go on.
    fn rows<const N: usize>(
        &self,
        name: &'static JNIStr,
        sig: impl Fn() -> Sig,
        volume: &str,
        since: Option<i64>,
        mut each: impl FnMut(&[&str; N]) -> bool,
    ) -> Result<(), MediaError> {
        let mut after = 0i64;
        loop {
            let numbers: Vec<i64> = since.into_iter().chain([after]).collect();
            let page = self
                .call(name, sig(), volume, &numbers, |env, got| {
                    text(env, &got.l()?)
                })
                .map_err(MediaError)?
                .ok_or_else(|| MediaError(format!("the query {name} failed")))?;
            let fields = fields(&page);
            let (rows, _) = fields.as_chunks::<N>();
            if rows.is_empty() {
                return Ok(());
            }
            for row in rows {
                after = row[0]
                    .parse()
                    .map_err(|_| MediaError(format!("row id {:?}", row[0])))?;
                if !each(row) {
                    return Ok(());
                }
            }
        }
    }
}

/// The fields of a page `MediaChanges` answers with: each ends with a NUL.
fn fields(page: &str) -> Vec<&str> {
    page.split_terminator('\0').collect()
}

impl MediaStore for Jni {
    fn volume_of(&self, path: &Path) -> Option<String> {
        self.string_of(jni_str!("volumeOf"), &path.to_string_lossy())
    }

    fn version(&self, volume: &str) -> Option<String> {
        self.string_of(jni_str!("version"), volume)
    }

    fn generation(&self, volume: &str) -> Option<i64> {
        let sig = jni_sig!((c: android.content.Context, v: JString) -> jlong);
        self.call(jni_str!("generation"), sig, volume, &[], |_, got| got.j())
            .ok()
            .filter(|g| *g >= 0)
    }

    fn changed(
        &self,
        volume: &str,
        since: i64,
        each: &mut dyn FnMut(MediaRow) -> bool,
    ) -> Result<(), MediaError> {
        let sig = || {
            jni_sig!((c: android.content.Context, v: JString, since: jlong, after: jlong)
                     -> JString)
        };
        let name = jni_str!("changed");
        self.rows(name, sig, volume, Some(since), |&[_, kind, path]| {
            path.is_empty()
                || each(MediaRow {
                    path: PathBuf::from(path),
                    dir: kind == "d",
                })
        })
    }

    fn census(&self, volume: &str) -> Result<Vec<(u64, u32)>, MediaError> {
        let mut counts: std::collections::HashMap<u64, u32> = std::collections::HashMap::new();
        let mut after = 0i64;
        loop {
            // One page: the last row id, then each row's parent; null when it failed.
            let sig = jni_sig!((c: android.content.Context, v: JString, after: jlong)
                               -> jlong[]);
            let page = self
                .call(jni_str!("census"), sig, volume, &[after], |env, got| {
                    let got = got.l()?;
                    if got.is_null() {
                        return Ok(Vec::new());
                    }
                    let got = env.as_cast::<JLongArray>(&got)?;
                    let mut page = vec![0i64; got.len(env)?];
                    got.get_region(env, 0, &mut page)?;
                    Ok(page)
                })
                .map_err(MediaError)?;
            let Some((&last, parents)) = page.split_first() else {
                return Err(MediaError("the census query failed".into()));
            };
            if parents.is_empty() {
                return Ok(counts.into_iter().collect());
            }
            for &p in parents {
                *counts.entry(p as u64).or_default() += 1;
            }
            after = last;
        }
    }

    fn folders(&self, volume: &str, keys: &[u64]) -> Vec<Option<PathBuf>> {
        let mut found: std::collections::HashMap<u64, PathBuf> = std::collections::HashMap::new();
        for chunk in keys.chunks(500) {
            let ids: Vec<i64> = chunk.iter().map(|&k| k as i64).collect();
            let page = self.with(|env| {
                let v = env.new_string(volume)?;
                let arr = env.new_long_array(ids.len())?;
                arr.set_region(env, 0, &ids)?;
                let got = env
                    .call_static_method(
                        &*self.class,
                        jni_str!("folders"),
                        jni_sig!((c: android.content.Context, v: JString, ids: jlong[])
                                 -> JString),
                        &[
                            JValue::Object(&self.context),
                            JValue::Object(&v),
                            JValue::Object(&arr),
                        ],
                    )?
                    .l()?;
                text(env, &got)
            });
            let page = page.unwrap_or_else(|e| {
                log::warn!("MediaStore folders: {e}");
                None
            });
            for [id, path] in fields(&page.unwrap_or_default()).as_chunks::<2>().0 {
                if let Ok(id) = id.parse::<u64>() {
                    found.insert(id, PathBuf::from(path));
                }
            }
        }
        keys.iter().map(|k| found.remove(k)).collect()
    }

    fn every_folder(&self, volume: &str, each: &mut dyn FnMut(PathBuf)) -> Result<(), MediaError> {
        let sig = || jni_sig!((c: android.content.Context, v: JString, after: jlong) -> JString);
        let name = jni_str!("allFolders");
        self.rows(name, sig, volume, None, |&[_, path]| {
            if !path.is_empty() {
                each(PathBuf::from(path));
            }
            true
        })
    }

    fn observe(&self, wake: Wake) -> bool {
        {
            let mut all = WAKE.lock().unwrap_or_else(|e| e.into_inner());
            all.retain(|w| w.strong_count() > 0);
            if !all
                .iter()
                .any(|w| std::ptr::addr_eq(w.as_ptr(), Arc::as_ptr(&wake)))
            {
                all.push(Arc::downgrade(&wake));
            }
        }
        self.with(|env| {
            env.call_static_method(
                &*self.class,
                jni_str!("observe"),
                jni_sig!((c: android.content.Context) -> bool),
                &[JValue::Object(&self.context)],
            )?
            .z()
        })
        .unwrap_or_else(|e| {
            log::warn!("MediaStore observer: {e}");
            false
        })
    }
}
