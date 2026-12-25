//! What the window asks of the system, done by the activity (`MainActivity.java`) over JNI:
//! open a file with another app, show its folder in the Files app, open a link, pick a folder.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use appcore::themes::System;
use dizzy_ui::system::{Ask, Pick};
use jni::objects::{JIntArray, JObject, JString};
use jni::refs::Global;
use jni::signature::MethodSignature;
use jni::strings::JNIStr;
use jni::{jni_sig, jni_str, JValue};
use winit::platform::android::activity::AndroidApp;

static APP: OnceLock<AndroidApp> = OnceLock::new();

pub fn set(app: AndroidApp) {
    let _ = APP.set(app);
}

pub fn hooks() -> dizzy_ui::system::Android {
    dizzy_ui::system::Android {
        open: |path| call_path(jni_str!("openPath"), path),
        reveal: |path| call_path(jni_str!("revealPath"), path),
        open_with: |path| call_path(jni_str!("openWith"), path),
        share: |path| call_path(jni_str!("sharePath"), path),
        choose: |id, path| {
            let path = text_of(path)?;
            with_activity(|env, activity| {
                let path = env.new_string(path)?;
                let args = [JValue::Int(id), JValue::Object(&path)];
                let sig = jni_sig!((id: jint, path: JString) -> JString);
                let got = env.call_method(activity, jni_str!("choosePath"), sig, &args)?;
                text(env, &got.l()?)
            })?
            .map_or(Ok(()), Err)
        },
        give_up: |id| {
            tell(
                jni_str!("giveUp"),
                jni_sig!((id: jint) -> void),
                &[JValue::Int(id)],
            )
        },
        haptic: || tell(jni_str!("haptic"), jni_sig!(() -> void), &[]),
        open_link: |url| call_str(jni_str!("openLink"), url),
        pick_folders: |_at, title| pick_folder(title).into_iter().collect(),
        text_dp,
        set_dark: |dark, surface| {
            let [r, g, b, a] = surface.into_rgba8();
            tell(
                jni_str!("setDark"),
                jni_sig!((dark: bool, surface: jint) -> void),
                &[
                    JValue::Bool(dark),
                    JValue::Int(i32::from_be_bytes([a, r, g, b])),
                ],
            )
        },
        choose_theme: |dark, ground| {
            let done = with_activity(|env, activity| {
                let ground = env.new_string(ground)?;
                let args = [
                    JValue::Int(dark.map_or(-1, i32::from)),
                    JValue::Object(&ground),
                ];
                let sig = jni_sig!((choice: jint, ground: JString) -> void);
                env.call_method(activity, jni_str!("chooseTheme"), sig, &args)
                    .map(drop)
            });
            if let Err(e) = done {
                log::error!("chooseTheme: {e}");
            }
        },
        look: || {
            let said = with_activity(|env, activity| {
                let sig = jni_sig!(() -> JString);
                let got = env.call_method(activity, jni_str!("systemLook"), sig, &[])?;
                text(env, &got.l()?)
            });
            match said {
                Ok(said) => System::parse(&said.unwrap_or_default()),
                Err(e) => {
                    log::error!("systemLook: {e}");
                    System::default()
                }
            }
        },
        shade: |dim, sheet, part| {
            let [r, g, b, _] = sheet.into_rgba8();
            let a = (part * 255.0).round() as u8;
            tell(
                jni_str!("shade"),
                jni_sig!((dim: jfloat, sheet: jint) -> void),
                &[
                    JValue::Float(dim),
                    JValue::Int(i32::from_be_bytes([a, r, g, b])),
                ],
            )
        },
        animates: || {
            let asked = with_activity(|env, activity| {
                env.call_method(activity, jni_str!("animates"), jni_sig!(() -> bool), &[])?
                    .z()
            });
            asked.unwrap_or_else(|e| {
                log::error!("animations: {e}");
                true
            })
        },
        files_allowed: || {
            with_activity(|env, activity| {
                env.call_method(activity, jni_str!("hasFiles"), jni_sig!(() -> bool), &[])?
                    .z()
            })
            .unwrap_or_else(|e| {
                log::error!("files access: {e}");
                true
            })
        },
        ask_files: || tell(jni_str!("askForFiles"), jni_sig!(() -> void), &[]),
        leave: || tell(jni_str!("leave"), jni_sig!(() -> void), &[]),
        empty_keyboard: || {
            if let Some(app) = APP.get() {
                winit::platform::android::empty_soft_keyboard(app);
            }
        },
        type_icon: |ext, dir, dp| {
            icon(|env, activity| {
                let ext = env.new_string(ext)?;
                env.call_method(
                    activity,
                    jni_str!("typeIcon"),
                    jni_sig!((ext: JString, dir: bool, dp: f32) -> jint[]),
                    &[JValue::Object(&ext), JValue::Bool(dir), JValue::Float(dp)],
                )?
                .l()
            })
        },
        package_icon: |path, dp| {
            let path = path.to_str()?;
            icon(|env, activity| {
                let path = env.new_string(path)?;
                env.call_method(
                    activity,
                    jni_str!("packageIcon"),
                    jni_sig!((path: JString, dp: f32) -> jint[]),
                    &[JValue::Object(&path), JValue::Float(dp)],
                )?
                .l()
            })
        },
        show_keyboard: || {
            show_keyboard();
            tell(jni_str!("keyboardAsked"), jni_sig!(() -> void), &[]);
        },
    }
}

/// Call the method `name` of the activity, which answers nothing.
fn tell(name: &'static JNIStr, sig: MethodSignature<'static, 'static>, args: &[JValue]) {
    let done = with_activity(|env, activity| env.call_method(activity, name, sig, args).map(drop));
    if let Err(e) = done {
        log::error!("{name}: {e}");
    }
}

/// The icon the activity draws in `call` (`MainActivity.typeIcon`, `packageIcon`): a square of
/// ARGB pixels, or null where the system has none.
fn icon(
    call: impl for<'l> FnOnce(&mut jni::Env<'l>, &JObject) -> jni::errors::Result<JObject<'l>>,
) -> Option<dizzy_ui::system::Icon> {
    let argb = with_activity(|env, activity| {
        let got = call(env, activity)?;
        if got.is_null() {
            return Ok(Vec::new());
        }
        let got = env.as_cast::<JIntArray>(&got)?;
        let mut argb = vec![0i32; got.len(env)?];
        got.get_region(env, 0, &mut argb)?;
        Ok(argb)
    })
    .unwrap_or_else(|e| {
        log::error!("icon: {e}");
        Vec::new()
    });
    let side = argb.len().isqrt();
    if side == 0 || side * side != argb.len() {
        return None;
    }
    let rgba = argb
        .iter()
        .flat_map(|&p| {
            let [a, r, g, b] = p.to_be_bytes();
            [r, g, b, a]
        })
        .collect();
    Some(dizzy_ui::system::Icon {
        side: u32::try_from(side).ok()?,
        rgba,
    })
}

/// Register MediaStore for the index's catch-up, through the activity's context.
pub fn install_media() {
    let done = with_activity(|env, activity| Ok(crate::media::install(env, activity)));
    match done {
        Ok(Ok(())) => {}
        Ok(Err(e)) | Err(e) => log::warn!("MediaStore catch-up is off: {e}"),
    }
}

/// Run `f` with the JNI environment of this thread and the activity.
pub fn with_activity<T>(
    f: impl FnOnce(&mut jni::Env, &JObject) -> jni::errors::Result<T>,
) -> Result<T, String> {
    let app = APP.get().ok_or("The app's activity is not ready")?;
    // SAFETY: the pointer is the process's JavaVM, which android-activity holds for the
    // process's life.
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as _) };
    let activity: jni::sys::jobject = app.activity_as_ptr() as _;
    vm.attach_current_thread(|env| -> jni::errors::Result<T> {
        // SAFETY: a global reference to the activity, which android-activity keeps alive
        // while the app runs (its own docs call the activity this way).
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&activity)? };
        f(env, activity.as_ref())
    })
    .map_err(|e| e.to_string())
}

/// Call the method `name` of the activity with `arg`; it answers with an error message or null.
fn call_str(name: &'static JNIStr, arg: &str) -> Result<(), String> {
    ask(name, arg)?.map_or(Ok(()), Err)
}

/// Call `String name(String)` on the activity; `None` for null.
fn ask(name: &'static JNIStr, arg: &str) -> Result<Option<String>, String> {
    with_activity(|env, activity| {
        let arg = env.new_string(arg)?;
        let sig = jni_sig!((arg: JString) -> JString);
        let got = env.call_method(activity, name, sig, &[JValue::Object(&arg)])?;
        text(env, &got.l()?)
    })
}

/// A Java string, or `None` for null.
pub fn text(env: &mut jni::Env, s: &JObject) -> jni::errors::Result<Option<String>> {
    if s.is_null() {
        return Ok(None);
    }
    env.as_cast::<JString>(s)?.try_to_string(env).map(Some)
}

fn call_path(name: &'static JNIStr, path: &Path) -> Result<(), String> {
    call_str(name, text_of(path)?)
}

/// `path` as a Java string can hold it, which is only valid text: a lossy copy of a name that
/// is not would name another file, or none.
fn text_of(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| {
        format!(
            "{} has a name Android apps cannot pass on (it is not valid text)",
            path.display()
        )
    })
}

fn show_keyboard() {
    if let Some(app) = APP.get() {
        app.show_soft_input(false);
    }
}

/// `MainActivity.showKeyboard`: the window has the focus now, which it had not when it asked for
/// the keyboard.
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MainActivity_showKeyboard(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    show_keyboard();
}

/// The window has drawn its first frame on the surface it has.
pub fn drawn() {
    tell(jni_str!("drawn"), jni_sig!(() -> void), &[]);
}

/// Whether the system is in its dark theme, from the activity's own configuration.
pub fn night() -> Option<bool> {
    with_activity(|env, activity| {
        env.call_method(activity, jni_str!("isNight"), jni_sig!(() -> bool), &[])?
            .z()
    })
    .map_err(|e| log::error!("night mode: {e}"))
    .ok()
}

/// A text size in sp as dp, with the person's text size (Settings > Display > Font size).
fn text_dp(sp: f32) -> f32 {
    with_activity(|env, activity| {
        env.call_method(
            activity,
            jni_str!("textDp"),
            jni_sig!((sp: f32) -> f32),
            &[JValue::Float(sp)],
        )?
        .f()
    })
    .unwrap_or_else(|e| {
        log::error!("text size: {e}");
        sp
    })
}

/// Ask for a folder with the system's picker; blocks until the person chooses or cancels.
fn pick_folder(title: &str) -> Option<PathBuf> {
    let got = ask(jni_str!("pickFolder"), title).unwrap_or_else(|e| {
        log::error!("folder picker: {e}");
        None
    });
    got.map(PathBuf::from)
}

/// `MainActivity.nativeAsk`: the activity hands the window a search that another app or the
/// launcher asked for (`MainActivity.takeAsk`). On the main thread, before the window runs
/// or while it does: the search waits in `dizzy_ui::system::ask`'s channel until the window
/// takes it.
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MainActivity_nativeAsk<'caller>(
    mut env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    query: JString<'caller>,
    keyboard: jni::sys::jboolean,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let query = text(env, &query)?.unwrap_or_default();
        dizzy_ui::system::ask(Ask::Search {
            query,
            keyboard: keyboard == jni::sys::JNI_TRUE,
        });
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

/// `MainActivity.nativeShow`: open the window at a folder, or at the file `name` in it,
/// which another app asked to show. As `nativeAsk`.
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MainActivity_nativeShow<'caller>(
    mut env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    folder: JString<'caller>,
    name: JString<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        if let Some(folder) = text(env, &folder)? {
            dizzy_ui::system::ask(Ask::Show {
                folder: folder.into(),
                name: text(env, &name)?,
            });
        }
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

/// `MainActivity.nativePick`: have the window choose a file for another app, whose request
/// `PickActivity` holds. `types` are the MIME types it takes, one a line. As `nativeAsk`.
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MainActivity_nativePick<'caller>(
    mut env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    id: jni::sys::jint,
    app: JString<'caller>,
    types: JString<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let types = text(env, &types)?.unwrap_or_default();
        dizzy_ui::system::ask(Ask::Pick(Pick {
            id,
            app: text(env, &app)?,
            types: types.lines().map(str::to_string).collect(),
        }));
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

/// `MainActivity.nativePickOver`: the request ended, with a file or without.
#[no_mangle]
pub extern "system" fn Java_io_github_neur0nz_dizzyspell_MainActivity_nativePickOver(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    id: i32,
) {
    dizzy_ui::system::ask(Ask::PickOver(id));
}
