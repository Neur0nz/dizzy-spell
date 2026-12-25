# Dizzy Spell on Android

The same window as the desktop app (`crates/ui`, Iced), run by an Android activity.

- `src/lib.rs`: `android_main`, which the activity calls on a thread of its own. It points
  the desktop's folders at the app's storage (settings and index in the app's private
  folder, the home folder to index at the phone's shared storage) and runs `dizzy_ui::main`.
- `src/activity.rs`: what the window asks of the system (open a file, show its folder, open
  a link, pick a folder), done by the activity over JNI.
- `src/a11y.rs`: TalkBack. The window's accessibility tree (`crates/ui/src/a11y`, read
  from the widgets after each frame) goes to accesskit_android, whose delegate on
  GameActivity's SurfaceView answers TalkBack with a node per text, field, row and button.
  A double-tap reaches the window as a tap in the middle of the node, a scroll as a wheel
  turn. Its Java class is embedded in the library (`embedded-dex`); nothing in `app/`.
- `src/headless.rs`: the engine without the window, for Java (`Headless.java`). Android may
  start the process for the file picker's provider alone, with no activity: `init` sets up
  the log and the folders as `android_main` does, once, whichever runs first. Searches go to
  `appcore::headless`, which asks the window's engine while it runs and otherwise opens the
  save read-only, never walking, and lets it go after a minute unused.
- `app/.../CatchUpJob.java`: keeps the save fresh while the app is closed. JobScheduler
  starts it when MediaStore's files change (a content-URI trigger, gathered for 30 s, at most
  10 min late; Android 11 and later), and it catches the save up from MediaStore's change
  counter (`appcore::headless::catch_up`, `Engine::catch_up_without_walking`), saves and
  ends. It never walks (no first index, no rebuild, no root MediaStore cannot answer for:
  those wait for the window's next start), and never runs once the window has started in the
  process: the window stops a running one and waits for it to save (`window_starting`)
  before it opens the save.
- `app/.../SearchProvider.java`: Dizzy Spell in the system's file picker (a
  DocumentsProvider). Its root's search box is answered by the index, in any app's Open
  dialog; browsing the root lists shared storage. Files under `/storage` only (canonical
  paths), read-only, and no folder picks (a tree grant would lend all-files access).
- `app/`: the Android app (Gradle). `MainActivity` extends GameActivity, whose text input
  carries the soft keyboard's words, asks for all-files access at start, and does the
  system's part of `activity.rs`.
- `app/.../Storage.java`: what counts as shared storage, for all of these: whether the app may
  read it, which paths are in it (a path from another app is resolved and checked there), and
  the system's names for them.
- Search from anywhere: `AskActivity` takes text selected in any app (its text selection
  menu's "Dizzy Spell"), text shared to the app and an assistant's search; `SearchTile` is
  the Quick Settings tile; `res/xml/shortcuts.xml` the launcher icon's shortcuts. All open
  `MainActivity` with the action `io.github.neur0nz.dizzyspell.SEARCH`, which hands the
  query to the window (`MainActivity.nativeAsk`, `activity.rs`, `dizzy_ui::system::ask`).
- Open at a place: `AskActivity` also takes a folder other apps ask to show ("Show in
  folder", ACTION_VIEW with a folder's type, or ACTION_VIEW_DOWNLOADS). `Place.java` reads the
  path; the window shows that folder, or the one file in it. When the app itself sends a
  folder to the Files app it leaves itself out (`MainActivity.others`).
- Choosing a file for another app: `PickActivity` answers ACTION_GET_CONTENT (an attach
  button). It stays, unseen, in the asking app's task to hold the request, while the window
  comes forward with a line saying who asks; a tap on a file hands over a read-only link to
  it, and Back or Cancel goes back with none. Apps that use ACTION_OPEN_DOCUMENT get the
  system's picker, which only `SearchProvider` can be part of.
- iced_winit is patched to take the activity (`vendor/README.md`).

## Building

The released APK is this build, signed again with the release key (`.github/workflows/release.yml`);
`try-install.sh` is what that workflow does with it on an emulator. A build of your own has your
debug key, and a phone will not put one over the other.

The APK needs the Android SDK and NDK. Android Studio installs both; a machine without it can
get them with the SDK's command-line tools (`sdkmanager`):

    python crates/android/build.py --help

It runs the Java code's unit tests (`app/src/test`) first. They need the SDK but no NDK or
device: `ANDROID_HOME=... ./gradlew testDebugUnitTest` in this folder.

The gate checks the Rust side without the NDK, with NativeActivity in place of
GameActivity (its C++ glue needs the NDK's compiler): `scripts/check.py` step `android-ui`,

    cargo clippy --target aarch64-linux-android -p dizzy-ui -p dizzy-android \
        --no-default-features --features dizzy-android/native -- -D warnings

