//! `advanced.conf`, in the settings folder (`%APPDATA%\dizzy-spell` on Windows): the few
//! options that Settings does not show but that can help on a computer where the window opens
//! slowly or draws wrongly. Plain text, `key = value` a line, read once at start; the program
//! writes it, with each option explained, when it is not there ([`write_template`]).
//!
//! Every option starts at `auto`, not at the value that means today, so that a better default
//! in a later version reaches a file written by this one. A line that cannot be read leaves
//! its option at `auto` and is told of in Settings ([`Advanced::problems`]). An environment
//! variable (`DIZZY_RENDERER`, `DIZZY_GRAPHICS_WAIT_MS`, `DIZZY_SCALE`,
//! `DIZZY_TEXT_SMOOTHING`, and for the renderer
//! `ICED_BACKEND` and `WGPU_BACKEND` too) wins over the file.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

pub const FILE: &str = "advanced.conf";

const TEMPLATE: &str = "\
# Dizzy Spell: advanced options.
# Most people never need these. A change takes effect when Dizzy Spell next starts:
# choose Quit in the tray menu, then open it again.
# Delete this file to go back to the defaults; the next start writes it again.

# What draws the windows.
#   auto      the graphics card, and the processor when the card crashes or takes too long
#   gpu       always the graphics card, however long it takes
#   software  always the processor: try this if windows flicker, stay blank or open slowly
renderer = auto

# How many seconds the graphics card may take to start before the processor draws instead.
#   auto      3 when you open a window, 20 when started in the background
#   0 to 600  that many seconds, 0 for no limit
graphics_wait_seconds = auto

# How large everything in the windows is, on top of the system's display scale.
#   auto       1
#   0.75 to 2  1.25 is a quarter larger
window_scale = auto

# How the edges of letters are smoothed on a screen at less than 200%.
#   auto  as Windows does (its ClearType setting); shades of grey elsewhere
#   grey  shades of grey: try this if letters have coloured edges
#   rgb   by the red, green and blue stripes of the screen's pixels, which is sharper
#   bgr   the same, for a screen with its stripes the other way round
text_smoothing = auto

# When to write how long each step of a start took to startup.log, in the logs folder.
#   auto    when a start is slow
#   always  at every start that opens a window
#   never
startup_log = auto

# Whether to write to slow.log, in the logs folder, when a window stops answering for a moment
# or a search is slow: what the time went on, never what you typed or the names of files.
#   auto    yes
#   never
slow_log = auto
";

/// What draws the windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Renderer {
    #[default]
    Auto,
    Gpu,
    Software,
}

/// How the edges of letters are smoothed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextSmoothing {
    #[default]
    Auto,
    Grey,
    Rgb,
    Bgr,
}

impl TextSmoothing {
    pub fn named(name: &str) -> Option<TextSmoothing> {
        match name {
            "auto" => Some(TextSmoothing::Auto),
            "grey" | "gray" => Some(TextSmoothing::Grey),
            "rgb" => Some(TextSmoothing::Rgb),
            "bgr" => Some(TextSmoothing::Bgr),
            _ => None,
        }
    }
}

/// When a start goes into `startup.log`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StartupLog {
    #[default]
    Slow,
    Always,
    Never,
}

/// Whether freezes and slow searches go into `slow.log`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SlowLog {
    #[default]
    Auto,
    Never,
}

/// The options as the file has them; `None` and the defaults for `auto`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Advanced {
    pub renderer: Renderer,
    /// Zero for no limit.
    pub graphics_wait: Option<Duration>,
    pub window_scale: Option<f32>,
    pub text_smoothing: TextSmoothing,
    pub startup_log: StartupLog,
    pub slow_log: SlowLog,
    /// The lines that could not be read, each as a sentence.
    pub problems: Vec<String>,
}

/// The options, as the file had them when this was first asked for: at the start.
pub fn get() -> &'static Advanced {
    static READ: OnceLock<Advanced> = OnceLock::new();
    READ.get_or_init(|| {
        // Android's settings folder is out of the person's reach, and a test must not follow
        // the file of whoever runs it.
        if cfg!(any(target_os = "android", test)) {
            return Advanced::default();
        }
        path().map(|p| read(&p)).unwrap_or_default()
    })
}

fn path() -> Option<PathBuf> {
    Some(crate::store::default_dir()?.join(FILE))
}

fn read(path: &Path) -> Advanced {
    match std::fs::read(path) {
        Ok(bytes) => parse(&String::from_utf8_lossy(&bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Advanced::default(),
        Err(e) => Advanced {
            problems: vec![format!("{FILE} could not be read: {e}.")],
            ..Advanced::default()
        },
    }
}

/// Write the file with every option at `auto`, unless there is one.
pub fn write_template() -> std::io::Result<()> {
    match path() {
        Some(p) => write_template_at(&p),
        None => Ok(()),
    }
}

fn write_template_at(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Never over a file that is there, even one that appeared since the start.
    let mut f = match std::fs::File::create_new(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e),
    };
    // Older Notepads show a file without carriage returns as one line.
    let text = if cfg!(windows) {
        TEMPLATE.replace('\n', "\r\n")
    } else {
        TEMPLATE.into()
    };
    f.write_all(text.as_bytes())
}

/// Options this version does not know are left alone, so that an older version reads a newer
/// file; but what is no `key = value` at all is told of.
fn parse(text: &str) -> Advanced {
    let mut a = Advanced::default();
    for (n, pair) in oskit::conf::pairs(text) {
        let mut wrong = |what: &str| {
            a.problems.push(format!("{FILE}, line {n}: {what}."));
        };
        let Some((key, value)) = pair else {
            wrong("expected an option, = and its value");
            continue;
        };
        // A comment may follow the value.
        let value = value.split('#').next().unwrap_or("").trim();
        let value = value.to_ascii_lowercase();
        // The last line for an option counts, `auto` included.
        match (key, value.as_str()) {
            ("renderer", v) => match v {
                "auto" => a.renderer = Renderer::Auto,
                "gpu" => a.renderer = Renderer::Gpu,
                "software" => a.renderer = Renderer::Software,
                _ => wrong("renderer is auto, gpu or software"),
            },
            ("graphics_wait_seconds", "auto") => a.graphics_wait = None,
            ("graphics_wait_seconds", v) => match number(v, 0.0, 600.0) {
                Some(s) => a.graphics_wait = Some(Duration::from_secs_f32(s)),
                None => wrong("graphics_wait_seconds is auto or a number from 0 to 600"),
            },
            ("window_scale", "auto") => a.window_scale = None,
            ("window_scale", v) => match number(v, 0.75, 2.0) {
                Some(s) => a.window_scale = Some(s),
                None => wrong("window_scale is auto or a number from 0.75 to 2"),
            },
            ("text_smoothing", v) => match TextSmoothing::named(v) {
                Some(s) => a.text_smoothing = s,
                None => wrong("text_smoothing is auto, grey, rgb or bgr"),
            },
            ("startup_log", v) => match v {
                "auto" => a.startup_log = StartupLog::Slow,
                "always" => a.startup_log = StartupLog::Always,
                "never" => a.startup_log = StartupLog::Never,
                _ => wrong("startup_log is auto, always or never"),
            },
            ("slow_log", v) => match v {
                "auto" => a.slow_log = SlowLog::Auto,
                "never" => a.slow_log = SlowLog::Never,
                _ => wrong("slow_log is auto or never"),
            },
            _ => {}
        }
    }
    a
}

/// `v` as a number from `least` to `most`; a decimal comma does too.
fn number(v: &str, least: f32, most: f32) -> Option<f32> {
    let n: f32 = v.replace(',', ".").parse().ok()?;
    (least..=most).contains(&n).then_some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_as_written_changes_nothing() {
        assert_eq!(parse(TEMPLATE), Advanced::default());
        assert_eq!(
            parse(&TEMPLATE.replace('\n', "\r\n")),
            Advanced::default(),
            "with Windows' line ends"
        );
        // Every option in it is one that is read: anything else as its value is refused.
        let wrong = parse(&TEMPLATE.replace("= auto", "= purple"));
        assert_eq!(wrong.problems.len(), 6, "{:?}", wrong.problems);
    }

    #[test]
    fn options_are_read_as_people_write_them() {
        let a = parse(
            "\u{feff}renderer=Software\r\n  graphics_wait_seconds = 1.5 # a slow card\n\
             window_scale = 1,25\ntext_smoothing = RGB\nstartup_log = always\nslow_log = never\nof_a_later_version = 7\n",
        );
        assert_eq!(
            a,
            Advanced {
                renderer: Renderer::Software,
                graphics_wait: Some(Duration::from_millis(1500)),
                window_scale: Some(1.25),
                text_smoothing: TextSmoothing::Rgb,
                startup_log: StartupLog::Always,
                slow_log: SlowLog::Never,
                problems: Vec::new(),
            }
        );
        assert_eq!(
            parse("graphics_wait_seconds = 0").graphics_wait,
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn a_line_that_cannot_be_read_is_told_of_and_the_rest_is_used() {
        let a = parse("renderer = cpu\nwindow_scale = 9\nnonsense\nstartup_log = never\n");
        assert_eq!(a.renderer, Renderer::Auto);
        assert_eq!(a.window_scale, None);
        assert_eq!(a.startup_log, StartupLog::Never);
        assert_eq!(
            a.problems,
            [
                "advanced.conf, line 1: renderer is auto, gpu or software.",
                "advanced.conf, line 2: window_scale is auto or a number from 0.75 to 2.",
                "advanced.conf, line 3: expected an option, = and its value.",
            ]
        );
        for v in ["NaN", "inf", "-1", "601", ""] {
            let a = parse(&format!("graphics_wait_seconds = {v}"));
            assert_eq!((a.graphics_wait, a.problems.len()), (None, 1), "{v:?}");
        }
    }

    #[test]
    fn the_file_is_written_once_and_never_over_a_changed_one() {
        let dir = testkit::TempDir::new();
        let path = dir.join("settings").join(FILE);
        assert_eq!(read(&path), Advanced::default(), "no file");
        write_template_at(&path).unwrap();
        assert_eq!(read(&path), Advanced::default());
        std::fs::write(&path, "window_scale = 1.5").unwrap();
        write_template_at(&path).unwrap();
        assert_eq!(read(&path).window_scale, Some(1.5));
    }
}
