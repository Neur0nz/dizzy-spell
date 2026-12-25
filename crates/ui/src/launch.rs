//! From the program's start to its first window.

use crate::*;

/// Runs the window: the desktop binary's `main`, and the Android app's after its activity is set.
pub fn main() -> iced::Result {
    // The helper that reads drives with administrator rights, before anything else: it runs
    // with them.
    if engine::admin::helper_if_asked() {
        return Ok(());
    }
    // A helper reading documents' text for `content:` searches.
    inside::serve_if_asked();
    // The helper that shows Explorer's own menu, before anything of the window starts.
    #[cfg(windows)]
    {
        let mut a = std::env::args_os().skip(1);
        let switch = a.next().unwrap_or_default();
        let waits = switch == shellmenu::READY;
        if waits || switch == shellmenu::SWITCH {
            if let Some(path) = a.next() {
                shellmenu::helper(Path::new(&path), waits);
            }
            return Ok(());
        }
    }
    startup::start();
    slow::start();
    // An installer's hook, which ends here. A downloaded update waits for `apply_at_start`.
    updates::startup();
    crash::install();
    crash::guard(run_window)
}

/// Everything else `main` does, under [`crash::guard`], so that a panic which ends it, or a
/// renderer that cannot start, is a crash the next start tells about.
fn run_window() -> iced::Result {
    choose_graphics();
    engine::tune_allocator();
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|a| a == "--icon-probe") {
        args.next();
        let out = args
            .next()
            .map_or_else(|| PathBuf::from("icon-probe"), PathBuf::from);
        let px = args.next().and_then(|a| a.to_str()?.parse().ok());
        if let Err(e) = fileicons::probe(&out, px) {
            eprintln!("icon probe: {e}");
        }
        return Ok(());
    }
    let start = shell::Start::from_args(args);
    // A copy already running takes the request and this one stops.
    let cmd = if start.summon {
        desk::Cmd::Summon
    } else if start.processes {
        desk::Cmd::Processes
    } else if start.space {
        desk::Cmd::Space
    } else if start.background {
        desk::Cmd::Wake
    } else {
        desk::Cmd::Show
    };
    if !start.background {
        startup::waited_for();
    }
    if std::env::var_os("DIZZY_NO_DESK").is_none() {
        if let desk::Instance::Handed = desk::claim(cmd) {
            return Ok(());
        }
        // The only copy now, so an update downloaded earlier can go in; this may end here. Not
        // when this copy runs alone because another was still stopping: that one may be saving,
        // and has handed its update over itself.
        if desk::listening() {
            updates::apply_at_start();
        }
    }
    startup::mark("only_copy");
    // For whoever looks for it; without it every option is at its default.
    if !cfg!(target_os = "android") && std::env::var_os("DIZZY_NO_SAVE").is_none() {
        let _ = advanced::write_template();
    }
    // The graphics drivers load on a thread of their own while the window is set up: about
    // half of what the first frame waited for.
    if std::env::var("ICED_BACKEND").map_or(true, |b| b == "wgpu") {
        iced_wgpu::window::prepare(renderer::rules(!start.background));
    }
    // Whether the system wants reduced motion, unless `DIZZY_MOTION=off` said so already.
    if !motion::system_off() {
        motion::ask_system();
    }
    // The bundled fonts, and Plex Sans Hebrew as the fallback for Hebrew.
    fonts::install();
    updates::spawn_checks();
    #[cfg(not(target_os = "android"))]
    a11y::desktop::start();
    iced::daemon(
        move || Shell::boot(start.clone()),
        Shell::update,
        Shell::view,
    )
    .title(Shell::title)
    .subscription(Shell::subscription)
    .theme(Shell::theme)
    .style(Shell::style)
    .scale_factor(|_, _| system::ui_scale())
    .default_font(SANS)
    .executor::<executor::Executor>()
    .run()
}

/// How frames reach the screen on Windows: Direct3D 12, each frame replacing the one waiting
/// (mailbox), unless `WGPU_BACKEND` or `ICED_PRESENT_MODE` says otherwise.
///
/// wgpu picks Vulkan first, which on NVIDIA cards goes through a layer on top of DXGI. With
/// its FIFO queue, the hover highlight lagged. In 0.3.0, which showed frames without
/// waiting, dragging and resizing the window lagged. Direct3D 12's flip-model swapchain is the one
/// Windows' compositor handles natively. Mailbox shows the newest frame at the next refresh
/// without blocking the app and without tearing, and Direct3D 12 always offers it.
///
/// A window being resized shows its last frame until there is one of its new size. iced_wgpu has
/// it shown as it is, not stretched (`vendor/README.md`), and `Shell::style` says what shows in
/// the strip a larger window uncovers.
///
/// Where the card or its driver has no Direct3D 12 (wgpu also leaves out Intel's Haswell, whose
/// support Intel removed), Windows still offers WARP, which runs it on the processor, as Linux
/// has llvmpipe. iced's own software renderer draws the windows then (`renderer::rules`): it
/// draws only what changed since the last frame. In the cloud, on four cores and in a window of
/// 1280 by 800, against llvmpipe (2026-12-23): the first results after 75 ms instead of 220,
/// 49 MB of memory instead of 158, 4 ms for a frame of wheel scrolling instead of 13. WARP is for
/// windows whose card was lost while they showed.
///
/// None of this was measured on Windows; it is reasoned from the Linux numbers (a hover paints
/// 6 ms after the pointer moves, a resize costs the app under 2 ms but for CJK names) and wgpu's
/// present modes.
fn choose_graphics() {
    // The software renderer after a crash in the graphics stack.
    renderer::choose();
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none() && std::env::var_os("ICED_PRESENT_MODE").is_none()
    {
        // First thing in `main`, before any other thread reads the environment.
        renderer::set_env("WGPU_BACKEND", "dx12");
        renderer::set_env("ICED_PRESENT_MODE", "mailbox");
    }
    // This one starts a thread.
    crate::smoothing::choose();
}
