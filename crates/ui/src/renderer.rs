//! What draws the windows: the graphics card, or the processor where the card cannot be
//! trusted.
//!
//! After a crash in the graphics stack (`crate::crash` says which are), later starts of the
//! same version draw with iced's software renderer instead, as they would on a machine with no
//! usable graphics card at all. So does a graphics card that was not ready in time at two
//! starts, with no quick one between ([`GRAPHICS_WAIT`]): a driver that hangs, or takes many
//! seconds, keeps the window from showing at all. The first such start draws in software too,
//! but the next tries the card again, since a computer busy with something else can be that
//! slow once.
//!
//! A card that is lost while the program runs (its driver was updated, say) is started again.
//! Lost three times in ten minutes, it is left alone until the next start of the program
//! (`vendor/README.md`, `restart_graphics`).
//!
//! A new version tries the graphics card again, and on Windows so does the next start after a
//! graphics driver was updated or the card changed ([`setup`]), or after "Try again" in
//! Settings, which says what draws the windows and why ([`drawing`]).
//! `DIZZY_RENDERER=software` or `gpu`, or `renderer` in `advanced.conf`, decides it by hand
//! (`gpu` also forgets the switch); `ICED_BACKEND` or `WGPU_BACKEND` set by the user are left
//! alone.

use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::advanced::{self, Renderer};

/// Present after a crash in the graphics stack, or a start it was late for: `software` (or
/// `late`, once late), the version and drivers ([`setup`]), and why.
const FILE: &str = "renderer";
/// How long the graphics card may take to be ready, from when its drivers start to load,
/// before the window is drawn without it. An ordinary start takes 0.1 to 0.3 s.
/// `graphics_wait_seconds` in `advanced.conf`, or `DIZZY_GRAPHICS_WAIT_MS`, sets another, 0 for
/// no limit.
const GRAPHICS_WAIT: Duration = Duration::from_secs(3);
/// The same at a start in the background, at sign-in say, when the computer is busy and nobody
/// waits. Not without end: until then the program answers nothing, the shortcut and a second
/// start included.
const BACKGROUND_WAIT: Duration = Duration::from_secs(20);

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What a graphics card's failure is remembered for: this version of the program and the
/// graphics drivers installed when it started. A new version tries the card again, and so does
/// the next start after a driver is updated or a card changed. Read once, at the start: a
/// driver updated while the program runs is not the one that then fails.
pub fn setup() -> &'static str {
    static SETUP: OnceLock<String> = OnceLock::new();
    SETUP.get_or_init(|| setup_of(VERSION, &drivers::installed()))
}

/// [`setup`] for `version` and the installed `drivers`, fit for a field of the renderer file.
fn setup_of(version: &str, drivers: &[String]) -> String {
    let mut s = version.to_owned();
    for d in drivers {
        s.push_str("; ");
        s.push_str(&d.replace(|c: char| c.is_control(), " "));
    }
    s
}

mod drivers {
    /// Each display adapter Windows has a driver for, by name and driver version, read from
    /// the registry: asking Direct3D would load the very driver that may crash.
    #[cfg(windows)]
    pub fn installed() -> Vec<String> {
        // The display adapters' class, with a numbered key for each. A number can be missing
        // where a card was removed; nobody has more than a few.
        const CLASS: &str =
            r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
        (0..32)
            .filter_map(|n| {
                let key = format!(r"{CLASS}\{n:04}");
                let version = read(&key, "DriverVersion")?;
                let name = read(&key, "DriverDesc").unwrap_or_default();
                Some(format!("{name} {version}"))
            })
            .collect()
    }

    /// Elsewhere there is no one place to ask, so only a new version of the program counts.
    #[cfg(not(windows))]
    pub fn installed() -> Vec<String> {
        Vec::new()
    }

    /// A text value of the machine's registry, if there is one.
    #[cfg(windows)]
    fn read(key: &str, value: &str) -> Option<String> {
        use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
        crate::win::reg::text(HKEY_LOCAL_MACHINE, key, value, RRF_RT_REG_SZ).ok()
    }
}

/// The environment variables this program set itself ([`set_env`]), by name, with commas.
const OURS: &str = "DIZZY_ENV_SET";

/// Set an environment variable for iced or wgpu to read, and note that it is ours: a program
/// started by this one inherits it, and another copy of this one (after an update, say) must
/// not take it for the user's choice. Only at the start, before other threads read the
/// environment.
pub fn set_env(name: &str, value: &str) {
    std::env::set_var(name, value);
    let ours = std::env::var(OURS).map_or(name.into(), |o| format!("{o},{name}"));
    std::env::set_var(OURS, ours);
}

/// Undo what a copy of this program that started this one set for itself.
fn forget_inherited() {
    if let Ok(ours) = std::env::var(OURS) {
        for name in ours.split(',').filter(|n| !n.is_empty()) {
            std::env::remove_var(name);
        }
        std::env::remove_var(OURS);
    }
}

/// The renderer the user asks for, and where: the environment, then `advanced.conf`. As it was
/// when first asked for, before this program sets a backend itself.
fn asked() -> (Renderer, &'static str) {
    static ASKED: OnceLock<(Renderer, &'static str)> = OnceLock::new();
    *ASKED.get_or_init(|| match std::env::var("DIZZY_RENDERER").as_deref() {
        Ok("software") => (Renderer::Software, "DIZZY_RENDERER"),
        Ok("gpu") => (Renderer::Gpu, "DIZZY_RENDERER"),
        Ok(_) => (Renderer::Auto, "DIZZY_RENDERER"),
        // A backend named in the environment wins over the file too.
        Err(_) if named_backend() => (Renderer::Auto, "the environment"),
        Err(_) => (advanced::get().renderer, advanced::FILE),
    })
}

/// Whether the environment names a backend for iced or wgpu.
fn named_backend() -> bool {
    ["ICED_BACKEND", "WGPU_BACKEND"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
}

/// Where what is remembered of the graphics card is kept.
fn file() -> Option<PathBuf> {
    Some(crate::crash::dir()?.join(FILE))
}

/// What is remembered of the graphics card as it is set up now.
fn past() -> Option<Past> {
    Past::parse(&fs::read_to_string(file()?).ok()?, setup())
}

/// Remember `past`, or forget what was.
fn remember(past: Option<&Past>) {
    let Some(file) = file() else {
        return;
    };
    let _ = match past {
        Some(past) => {
            let _ = file.parent().map(fs::create_dir_all);
            fs::write(file, past.line(setup()))
        }
        None => fs::remove_file(file),
    };
}

/// How the graphics card did at earlier starts, where it did not do well.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Past {
    /// It was late, `at` this step of its start. The next start tries it again.
    Late { at: String },
    /// It is not tried any more.
    Failed(Why),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    /// How, for whoever reads the file.
    Crashed(String),
    /// Late at two starts with no quick one between, `at` this step the second time.
    LateTwice { at: String },
}

/// The file's words before the step for a card that was late twice.
const LATE_TWICE: &str = "the graphics card was late twice, at: ";

impl Past {
    /// Read the file's one line: what, for which [`setup`], and why. `None` for another setup.
    fn parse(file: &str, setup: &str) -> Option<Past> {
        let mut fields = file.lines().next()?.split('\t');
        let what = fields.next()?;
        if fields.next()? != setup {
            return None;
        }
        let why = fields.next().unwrap_or("");
        match what {
            "late" => Some(Past::Late { at: why.into() }),
            "software" => Some(Past::Failed(match why.strip_prefix(LATE_TWICE) {
                Some(at) => Why::LateTwice { at: at.into() },
                None => Why::Crashed(why.into()),
            })),
            _ => None,
        }
    }

    fn line(&self, setup: &str) -> String {
        match self {
            Past::Late { at } => format!("late\t{setup}\t{at}\n"),
            Past::Failed(Why::LateTwice { at }) => {
                format!("software\t{setup}\t{LATE_TWICE}{at}\n")
            }
            Past::Failed(Why::Crashed(how)) => format!("software\t{setup}\t{how}\n"),
        }
    }

    fn failed(self) -> Option<Why> {
        match self {
            Past::Failed(why) => Some(why),
            Past::Late { .. } => None,
        }
    }
}

/// Why this run does not try the graphics card, when it does not.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Spared {
    /// The user asks for it, here.
    Asked(&'static str),
    /// The card failed at earlier starts.
    Failed(Why),
    /// There is none ([`no_card`]).
    NoCard,
}

/// Whether Linux has no graphics card a program can draw with, as in a virtual machine or on a
/// server. The drivers, tens of megabytes, need not be loaded to find that out.
#[cfg(target_os = "linux")]
fn no_card() -> bool {
    // What each kind of driver makes: the kernel's own, NVIDIA's (without its display part), and
    // Windows' for the Linux inside it.
    fs::read_dir("/dev/dri").map_or(true, |mut d| d.next().is_none())
        && !["/dev/nvidiactl", "/dev/dxg"]
            .iter()
            .any(|card| std::path::Path::new(card).exists())
}

#[cfg(not(target_os = "linux"))]
fn no_card() -> bool {
    false
}

static SPARED: OnceLock<Spared> = OnceLock::new();

/// Choose the renderer before iced reads the environment: the software one when asked, where
/// there is no graphics card, or after a graphics crash in this version, unless the user named a backend themselves.
pub fn choose() {
    forget_inherited();
    // Read before any driver loads.
    setup();
    let spared = match asked() {
        (Renderer::Software, by) => Some(Spared::Asked(by)),
        (Renderer::Gpu, _) => {
            forget_failure();
            None
        }
        (Renderer::Auto, _) if named_backend() => None,
        (Renderer::Auto, _) => match past().and_then(Past::failed) {
            Some(why) => Some(Spared::Failed(why)),
            None => no_card().then_some(Spared::NoCard),
        },
    };
    if let Some(spared) = spared {
        let _ = SPARED.set(spared);
        set_env("ICED_BACKEND", "tiny-skia");
    }
}

/// Forget that the graphics card failed: the next start tries it again.
pub fn forget_failure() {
    remember(None);
}

/// The graphics stack crashed, `how`: later starts do without the card, unless the software
/// renderer is what crashed.
pub fn crashed(how: &str) {
    // A late card's driver may still crash on the thread left behind with it, once the window
    // draws in software.
    if software() != Some(true) || iced_wgpu::window::compositor::late().is_some() {
        remember(Some(&Past::Failed(Why::Crashed(how.into()))));
    }
}

/// Whether this run draws in software because the graphics card failed before.
pub fn spared_for_failing() -> bool {
    matches!(SPARED.get(), Some(Spared::Failed(_)))
}

/// What draws the windows, for Settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drawing {
    /// Whether and why, as sentences.
    pub words: String,
    /// Whether starting again with the card's failure forgotten may bring it back.
    pub again: bool,
}

/// What draws the windows, and why it is not the graphics card where it is not. `None` until a
/// window has its renderer; the same after that until a graphics card is lost.
pub fn drawing() -> Option<&'static Drawing> {
    type Graphics = &'static (String, String);
    static DRAWING: Mutex<Option<(Graphics, &'static Drawing)>> = Mutex::new(None);
    let now = graphics()?;
    let mut drawing = DRAWING.lock().unwrap_or_else(|e| e.into_inner());
    match *drawing {
        Some((of, words)) if std::ptr::eq(of, now) => Some(words),
        _ => {
            let late = iced_wgpu::window::compositor::late().is_some();
            // Late for the second time now: the next start does not try the card either.
            let spared = SPARED.get().cloned().or_else(|| {
                let past = past().filter(|_| late)?;
                past.failed().map(Spared::Failed)
            });
            let lost = iced_wgpu::window::compositor::was_lost();
            let (backend, adapter) = now;
            // Leaked, as `now` is: a few times in a run at most.
            let words = Box::leak(Box::new(drawing_of(
                backend,
                adapter,
                spared.as_ref(),
                late,
                lost,
            )));
            *drawing = Some((now, words));
            Some(words)
        }
    }
}

/// `late` and `lost` say whether the graphics card was, in this run.
fn drawing_of(
    backend: &str,
    adapter: &str,
    spared: Option<&Spared>,
    late: bool,
    lost: bool,
) -> Drawing {
    // WARP, which Windows offers in place of a card that is lost or has no Direct3D 12.
    let warp = adapter.contains("Basic Render");
    let (words, again) = if lost && (warp || backend == "tiny-skia") {
        (
            "The processor draws the windows this time, because the graphics card stopped \
             working. The next start tries it again. A newer driver for the card may help."
                .into(),
            true,
        )
    } else if backend != "tiny-skia" {
        if warp {
            (
                "The processor draws the windows, through Windows: no graphics card here \
                 works with Direct3D 12. A newer driver for the card may help."
                    .into(),
                false,
            )
        } else {
            // Mesa's, in a virtual machine or without the card's driver.
            let what = if adapter.starts_with("llvmpipe") {
                format!("The processor draws the windows, as {adapter}.")
            } else {
                format!("{adapter} draws the windows.")
            };
            (what, false)
        }
    } else {
        match spared {
            Some(Spared::Asked(by)) => (
                format!("The processor draws the windows, as {by} asks."),
                false,
            ),
            Some(Spared::Failed(why)) => (
                format!(
                    "The processor draws the windows, because the graphics card {}. It is \
                     tried again after {}.",
                    match why {
                        Why::LateTwice { .. } => "took too long to start, twice",
                        Why::Crashed(_) => "or its driver crashed",
                    },
                    if cfg!(windows) {
                        "a driver update or a new version of Dizzy Spell"
                    } else {
                        "a new version of Dizzy Spell"
                    }
                ),
                true,
            ),
            Some(Spared::NoCard) => (
                "The processor draws the windows: this computer has no graphics card.".into(),
                false,
            ),
            None if late => (
                "The processor draws the windows this time, because the graphics card took too \
                 long to start. The next start tries it again."
                    .into(),
                true,
            ),
            None if std::env::var_os("ICED_BACKEND").is_some() => (
                "The processor draws the windows, as ICED_BACKEND asks.".into(),
                false,
            ),
            None => (
                "The processor draws the windows: no graphics card that works was found. A \
                 newer driver for the card may help."
                    .into(),
                false,
            ),
        }
    };
    Drawing { words, again }
}

/// How to start the graphics card: it has [`GRAPHICS_WAIT`] when someone waits for the window
/// (`waited`), and [`BACKGROUND_WAIT`] at a start in the background. Asked for by hand, it has
/// however long it takes, and so does a backend named in `ICED_BACKEND`, which leaves iced
/// nothing to fall back to. Windows and Linux only: the other systems' drivers are not of every
/// age and maker.
///
/// Where there is no card, a driver that draws with the processor in its place (a virtual
/// machine's, say) is passed over, unless it is asked for in one of these ways: the software
/// renderer is better at it (`crate::launch`). Not on Android, where that one was never tried and
/// only an emulator has no card.
pub fn rules(waited: bool) -> iced_wgpu::window::compositor::Rules {
    let by_hand = asked().0 == Renderer::Gpu || std::env::var_os("ICED_BACKEND").is_some();
    let any_wait = by_hand || !cfg!(any(windows, target_os = "linux"));
    let wait = std::env::var("DIZZY_GRAPHICS_WAIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .or(advanced::get().graphics_wait)
        .unwrap_or(if waited {
            GRAPHICS_WAIT
        } else {
            BACKGROUND_WAIT
        });
    iced_wgpu::window::compositor::Rules {
        limit: (!any_wait && !wait.is_zero()).then_some(wait),
        processor: by_hand || asked().1 == "the environment" || cfg!(target_os = "android"),
    }
}

/// The window's renderer is made: remember whether the graphics card was late for it.
pub fn made() {
    // In the background it may take longer without being late: that is no proof it is well.
    let quick = iced_wgpu::window::compositor::steps()
        .1
        .iter()
        .any(|(step, at)| *step == "pipelines" && *at <= GRAPHICS_WAIT);
    let late = iced_wgpu::window::compositor::late();
    let before = past();
    let after = after_start(before.as_ref(), late, quick);
    if after != before {
        remember(after.as_ref());
    }
}

/// What is remembered, `before` until now, after a start at which the graphics card was `late`
/// (at which step) or `quick`, or neither.
fn after_start(before: Option<&Past>, late: Option<&str>, quick: bool) -> Option<Past> {
    match (before, late) {
        // Tried all the same, the user having named a backend: that says nothing new.
        (Some(Past::Failed(_)), _) => before.cloned(),
        (Some(Past::Late { .. }), Some(at)) => Some(Past::Failed(Why::LateTwice { at: at.into() })),
        (Some(Past::Late { .. }), None) if quick => None,
        (Some(Past::Late { .. }), None) => before.cloned(),
        (None, late) => late.map(|at| Past::Late { at: at.into() }),
    }
}

/// The backend and adapter the window draws with, once the renderer is made.
pub fn graphics() -> Option<&'static (String, String)> {
    iced_winit::graphics()
}

/// Whether the window draws with the software renderer. Unknown before the renderer is made,
/// when it goes by the environment.
pub fn software() -> Option<bool> {
    graphics().map(|(backend, _)| backend == "tiny-skia")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is remembered for the setup `setup` when the file says `file`.
    fn failed(file: &str, setup: &str) -> bool {
        matches!(Past::parse(file, setup), Some(Past::Failed(_)))
    }

    #[test]
    fn the_file_reads_back_as_it_was_written() {
        let at = |s: &str| s.to_string();
        for (past, file) in [
            (
                Past::Late { at: at("adapter") },
                "late\t1.0; HD 1\tadapter\n",
            ),
            (
                Past::Failed(Why::LateTwice { at: at("device") }),
                "software\t1.0; HD 1\tthe graphics card was late twice, at: device\n",
            ),
            (
                Past::Failed(Why::Crashed(at("a panic in wgpu"))),
                "software\t1.0; HD 1\ta panic in wgpu\n",
            ),
        ] {
            assert_eq!(past.line("1.0; HD 1"), file);
            assert_eq!(Past::parse(file, "1.0; HD 1"), Some(past));
            assert_eq!(Past::parse(file, "1.1; HD 1"), None, "another version");
        }
        assert_eq!(Past::parse("", "1.0"), None);
    }

    #[test]
    fn an_updated_driver_is_tried_again() {
        let old = setup_of("1.0", &["Intel HD 4600 20.19.15".into()]);
        let file = format!("software\t{old}\ta crash in the graphics driver\n");
        assert!(failed(&file, &old));
        // Updated, a card added, or a new version of the program.
        for (v, d) in [
            ("1.0", vec!["Intel HD 4600 20.19.16"]),
            ("1.0", vec!["Intel HD 4600 20.19.15", "GeForce 32.0.1"]),
            ("1.1", vec!["Intel HD 4600 20.19.15"]),
        ] {
            let d: Vec<String> = d.into_iter().map(String::from).collect();
            assert!(!failed(&file, &setup_of(v, &d)));
        }
        // A name cannot break the file's one line of tabbed fields.
        assert_eq!(setup_of("1.0", &["a\tb\n1".into()]), "1.0; a b 1");
    }

    #[test]
    fn settings_say_what_draws_the_windows_and_offer_the_card_again_only_when_that_may_help() {
        let gpu = drawing_of("wgpu", "GeForce RTX 2070", None, false, false);
        assert_eq!(gpu.words, "GeForce RTX 2070 draws the windows.");
        assert!(!gpu.again);
        let warp = drawing_of("wgpu", "Microsoft Basic Render Driver", None, false, false);
        assert!(warp.words.contains("Direct3D 12") && !warp.again);

        let soft = |spared: Option<Spared>, late| {
            let d = drawing_of("tiny-skia", "", spared.as_ref(), late, false);
            assert!(d.words.starts_with("The processor draws"), "{}", d.words);
            d
        };
        let by_file = soft(Some(Spared::Asked(advanced::FILE)), false);
        assert!(by_file.words.contains("advanced.conf") && !by_file.again);
        let late = Why::LateTwice {
            at: "device".into(),
        };
        let late = soft(Some(Spared::Failed(late)), false);
        assert!(late.words.contains("too long") && late.again);
        let crashed = Why::Crashed("a panic in wgpu".into());
        let crashed = soft(Some(Spared::Failed(crashed)), false);
        assert!(crashed.words.contains("crashed") && crashed.again);
        let this_time = soft(None, true);
        assert!(this_time.words.contains("The next start") && this_time.again);
        assert!(!soft(None, false).again, "no card that works");
        assert!(!soft(Some(Spared::NoCard), false).again);

        // Lost while the program ran: started again, or given up.
        let lost = |backend, adapter| drawing_of(backend, adapter, None, false, true);
        assert_eq!(lost("Dx12", "GeForce RTX 2070"), gpu);
        for processor in [
            lost("Dx12", "Microsoft Basic Render Driver"),
            lost("tiny-skia", "CPU"),
        ] {
            assert!(processor.words.contains("stopped working") && processor.again);
        }
    }

    #[test]
    fn a_card_late_twice_in_a_row_is_not_waited_for_again() {
        let once = after_start(None, Some("adapter"), false);
        assert!(matches!(once, Some(Past::Late { .. })));
        let twice = after_start(once.as_ref(), Some("device"), false);
        assert!(matches!(twice, Some(Past::Failed(Why::LateTwice { .. }))));
        // Quick after being late once: forgotten. In time only for a start in the background:
        // still remembered.
        assert_eq!(after_start(once.as_ref(), None, true), None);
        assert_eq!(after_start(once.as_ref(), None, false), once);
        // Tried again by hand, the card stays given up on.
        assert_eq!(after_start(twice.as_ref(), None, true), twice);
        assert_eq!(after_start(twice.as_ref(), Some("adapter"), false), twice);
    }
}
