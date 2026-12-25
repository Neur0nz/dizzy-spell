//! Connect a window with a renderer.
use crate::core::Color;
use crate::graphics::color;
use crate::graphics::compositor;
use crate::graphics::error;
use crate::graphics::{self, Shell, Viewport};
use crate::settings::{self, Settings};
use crate::{Engine, Renderer};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A window graphics backend for iced powered by `wgpu`.
pub struct Compositor {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    engine: Engine,
    settings: Settings,
    /// Set once the device is lost (dizzy-spell patch, see `watch`).
    lost: Arc<AtomicBool>,
}

/// A compositor error.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// The surface creation failed.
    #[error("the surface creation failed: {0}")]
    SurfaceCreationFailed(#[from] wgpu::CreateSurfaceError),
    /// The surface is not compatible.
    #[error("the surface is not compatible")]
    IncompatibleSurface,
    /// No adapter was found for the options requested.
    #[error("no adapter was found for the options requested: {0:?}")]
    NoAdapterFound(String),
    /// No device request succeeded.
    #[error("no device request succeeded: {0:?}")]
    RequestDeviceFailed(Vec<(wgpu::Limits, wgpu::RequestDeviceError)>),
    /// The graphics drivers were not ready in time (dizzy-spell patch, see `Rules`).
    #[error("the graphics drivers were not ready in time, at: {0}")]
    TooSlow(&'static str),
    /// What there is draws with the processor, as iced's software renderer does better
    /// (dizzy-spell patch, see `Rules`).
    #[error("there is no graphics card: {0} draws with the processor")]
    NoCard(String),
    /// An earlier compositor of this run gave the graphics card up (dizzy-spell patch).
    #[error("the graphics card was given up earlier in this run")]
    GivenUp,
}

impl From<Error> for graphics::Error {
    fn from(error: Error) -> Self {
        Self::GraphicsAdapterNotFound {
            backend: "wgpu",
            reason: error::Reason::RequestFailed(error.to_string()),
        }
    }
}

impl Compositor {
    /// Requests a new [`Compositor`] with the given [`Settings`].
    ///
    /// Returns `None` if no compatible graphics adapter could be found.
    pub async fn request<W: compositor::Window>(
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        mut settings: Settings,
        compatible_window: Option<W>,
        shell: Shell,
    ) -> Result<Self, Error> {
        // What the losses of this run leave to draw with (dizzy-spell patch).
        #[cfg(target_arch = "wasm32")]
        let on_processor = false;
        #[cfg(not(target_arch = "wasm32"))]
        let on_processor = match start::left() {
            start::Left::Card => false,
            start::Left::Warp => {
                settings.backends = wgpu::Backends::DX12;
                true
            }
            start::Left::Nothing => return Err(Error::GivenUp),
        };

        let instance = match early_instance(settings.backends)? {
            Some(instance) => instance,
            None => {
                wgpu::util::new_instance_with_webgpu_detection(
                    &instance_descriptor(settings.backends),
                )
                .await
            }
        };

        log::info!("{settings:#?}");

        #[cfg(not(target_arch = "wasm32"))]
        if log::max_level() >= log::LevelFilter::Info {
            let available_adapters: Vec<_> = instance
                .enumerate_adapters(settings.backends)
                .iter()
                .map(wgpu::Adapter::get_info)
                .collect();
            log::info!("Available adapters: {available_adapters:#?}");
        }

        #[allow(unsafe_code)]
        let compatible_surface = compatible_window
            .and_then(|window| instance.create_surface(window).ok());

        // With a time limit the rest runs on a thread of its own, which is left behind when it
        // is late (dizzy-spell patch, see `Rules`). The surface is made above, on the window's
        // thread, the only one winit hands the window out on.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(until) = start::limit() {
            return start::within(until, move || {
                futures::executor::block_on(Self::with_surface(
                    settings,
                    on_processor,
                    instance,
                    compatible_surface,
                    shell,
                ))
            });
        }

        Self::with_surface(
            settings,
            on_processor,
            instance,
            compatible_surface,
            shell,
        )
        .await
    }

    /// The rest of [`Compositor::request`]: the adapter, the device and the pipelines.
    /// `on_processor` takes only an adapter that draws with the processor.
    async fn with_surface(
        settings: Settings,
        on_processor: bool,
        instance: wgpu::Instance,
        compatible_surface: Option<wgpu::Surface<'static>>,
        shell: Shell,
    ) -> Result<Self, Error> {
        let adapter_options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::from_env()
                .unwrap_or(wgpu::PowerPreference::HighPerformance),
            compatible_surface: compatible_surface.as_ref(),
            force_fallback_adapter: on_processor,
        };

        #[cfg(not(target_arch = "wasm32"))]
        let desktops = match wgpu::PowerPreference::from_env() {
            None if !on_processor => desktops_adapter(
                &instance,
                settings.backends,
                compatible_surface.as_ref(),
            ),
            _ => None,
        };
        #[cfg(target_arch = "wasm32")]
        let desktops = None;

        let adapter = match desktops {
            Some(adapter) => adapter,
            None => {
                instance.request_adapter(&adapter_options).await.map_err(
                    |_error| {
                        Error::NoAdapterFound(format!("{adapter_options:?}"))
                    },
                )?
            }
        };

        let info = adapter.get_info();
        log::info!("Selected: {info:#?}");

        #[cfg(not(target_arch = "wasm32"))]
        if info.device_type == wgpu::DeviceType::Cpu && start::spares_processor()
        {
            return Err(Error::NoCard(info.name));
        }

        #[cfg(not(target_arch = "wasm32"))]
        start::step("adapter");

        let (format, alpha_mode) = compatible_surface
            .as_ref()
            .and_then(|surface| {
                let capabilities = surface.get_capabilities(&adapter);

                let formats = capabilities.formats.iter().copied();

                log::info!("Available formats: {formats:#?}");

                let mut formats = formats.filter(|format| {
                    format.required_features() == wgpu::Features::empty()
                });

                let format = if color::GAMMA_CORRECTION {
                    formats.find(wgpu::TextureFormat::is_srgb)
                } else {
                    formats.find(|format| !wgpu::TextureFormat::is_srgb(format))
                };

                let format = format.or_else(|| {
                    log::warn!("No format found!");

                    capabilities.formats.first().copied()
                });

                let alpha_modes = capabilities.alpha_modes;

                log::info!("Available alpha modes: {alpha_modes:#?}");

                let preferred_alpha = if alpha_modes
                    .contains(&wgpu::CompositeAlphaMode::PostMultiplied)
                {
                    wgpu::CompositeAlphaMode::PostMultiplied
                } else if alpha_modes
                    .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
                {
                    wgpu::CompositeAlphaMode::PreMultiplied
                } else {
                    wgpu::CompositeAlphaMode::Auto
                };

                format.zip(Some(preferred_alpha))
            })
            .ok_or(Error::IncompatibleSurface)?;

        log::info!(
            "Selected format: {format:?} with alpha mode: {alpha_mode:?}"
        );

        #[cfg(target_arch = "wasm32")]
        let limits = [wgpu::Limits::downlevel_webgl2_defaults()
            .using_resolution(adapter.limits())];

        #[cfg(not(target_arch = "wasm32"))]
        let limits =
            [wgpu::Limits::default(), wgpu::Limits::downlevel_defaults()];

        // The largest texture the card has, not the least every card has: a window larger than
        // the limit (three 4K screens wide, or 2048 pixels on an old card) is an error that
        // ends the program (dizzy-spell patch).
        let limits = limits.into_iter().map(|limits| {
            wgpu::Limits {
                max_bind_groups: 2,
                max_non_sampler_bindings: 2048,
                ..limits
            }
            .using_resolution(adapter.limits())
        });

        // What text smoothed by an LCD's stripes is blended with, where the app wants it and
        // the card has it (dizzy-spell patch, see cryoglyph).
        let required_features = match crate::graphics::text::glyph::smoothing() {
            crate::graphics::text::glyph::Smoothing::Grey => {
                wgpu::Features::empty()
            }
            _ => adapter.features() & wgpu::Features::DUAL_SOURCE_BLENDING,
        };

        let mut errors = Vec::new();

        for required_limits in limits {
            let result = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some(
                        "iced_wgpu::window::compositor device descriptor",
                    ),
                    required_features,
                    required_limits: required_limits.clone(),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                    trace: wgpu::Trace::Off,
                    experimental_features: wgpu::ExperimentalFeatures::disabled(
                    ),
                })
                .await;

            match result {
                Ok((device, queue)) => {
                    #[cfg(not(target_arch = "wasm32"))]
                    start::step("device");
                    let lost = watch(&device, shell.clone());
                    let engine = Engine::new(
                        &adapter,
                        device,
                        queue,
                        format,
                        settings.antialiasing,
                        shell,
                    );
                    #[cfg(not(target_arch = "wasm32"))]
                    start::step("pipelines");

                    return Ok(Compositor {
                        instance,
                        adapter,
                        format,
                        alpha_mode,
                        engine,
                        settings,
                        lost,
                    });
                }
                Err(error) => {
                    errors.push((required_limits, error));
                }
            }
        }

        Err(Error::RequestDeviceFailed(errors))
    }
}

/// The graphics card the desktop is on, or else the one that is most of a card; `None` where
/// none can draw in the window (dizzy-spell patch).
///
/// Every system names that one first: Windows the card of the main display, or the one chosen
/// for the program in its settings; Linux the one Mesa says the desktop uses. Upstream asks for
/// the fastest. In a laptop with two that wakes the one that otherwise sleeps, which takes a
/// second or more and several watts for as long as the program runs, to draw a list of names;
/// and each frame is copied to the other card, which has the screen.
#[cfg(not(target_arch = "wasm32"))]
fn desktops_adapter(
    instance: &wgpu::Instance,
    backends: wgpu::Backends,
    surface: Option<&wgpu::Surface<'_>>,
) -> Option<wgpu::Adapter> {
    instance
        .enumerate_adapters(backends)
        .into_iter()
        .filter(|adapter| {
            surface
                .is_none_or(|surface| adapter.is_surface_supported(surface))
        })
        // The first of the least.
        .min_by_key(|adapter| after_a_card(adapter.get_info().device_type))
}

/// How far from a graphics card this is. OpenGL does not say what it draws with (`Other`).
fn after_a_card(what: wgpu::DeviceType) -> u8 {
    match what {
        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::Other => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
    }
}

fn instance_descriptor(backends: wgpu::Backends) -> wgpu::InstanceDescriptor {
    wgpu::InstanceDescriptor {
        backends,
        flags: if cfg!(feature = "strict-assertions") {
            wgpu::InstanceFlags::debugging()
        } else {
            wgpu::InstanceFlags::empty()
        },
        ..Default::default()
    }
}

/// How the app wants the graphics card started (dizzy-spell patch).
#[derive(Debug, Clone, Copy, Default)]
pub struct Rules {
    /// How long the first compositor may take, counted from `prepare`. Later than that, the
    /// thread at work on it is left behind and iced falls back to its software renderer: a
    /// driver that hangs, or takes many seconds, otherwise keeps the window from showing.
    /// What follows the instance gets at least half of it, however long the program took to
    /// ask for a compositor.
    ///
    /// A card that was lost has [`AGAIN`] to start again, where there is a limit at all.
    pub limit: Option<std::time::Duration>,
    /// Whether to draw with an adapter that runs on the processor (llvmpipe, or WARP on Windows)
    /// where there is no other. If not, iced falls back to its software renderer, which draws
    /// only what changed: the program starts sooner and takes a third of the memory.
    pub processor: bool,
}

/// How long a graphics card that was lost may take to start again (dizzy-spell patch). Longer
/// than at the start: a driver that is being updated takes a while, and what is left if it is
/// late shows nothing on Windows ([`start::Left::Warp`]).
#[cfg(not(target_arch = "wasm32"))]
const AGAIN: std::time::Duration = std::time::Duration::from_secs(20);

#[cfg(not(target_arch = "wasm32"))]
pub use start::{late, steps, was_lost};

#[cfg(not(target_arch = "wasm32"))]
mod start {
    use super::{AGAIN, Error, Rules};

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::time::{Duration, Instant};

    /// What the compositors of this run may still draw with.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Left {
        /// The graphics card, or whatever else wgpu likes best.
        Card,
        /// Windows' own Direct3D 12 adapter, which runs on the processor.
        ///
        /// iced's software renderer copies its picture to the window with GDI, and Windows
        /// shows none of that in a window that a swapchain such as wgpu's has presented to
        /// (`DXGI_SWAP_EFFECT_FLIP_DISCARD`), not even once the swapchain is gone.
        Warp,
        /// Nothing of wgpu's: iced falls back to its software renderer.
        Nothing,
    }

    impl Left {
        /// What is left once this was lost too often, on Windows or elsewhere.
        pub(super) fn once_lost(self, windows: bool) -> Self {
            match self {
                Self::Card if windows => Self::Warp,
                Self::Card | Self::Warp | Self::Nothing => Self::Nothing,
            }
        }
    }

    static LEFT: Mutex<Left> = Mutex::new(Left::Card);
    static WAS_LOST: AtomicBool = AtomicBool::new(false);
    /// When what is left was lost.
    static LOST: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
    /// When the first compositor must be made by, and the least the steps after the instance
    /// get.
    static UNTIL: Mutex<Option<(Instant, Duration)>> = Mutex::new(None);
    /// Whether a card that was lost has a limit too, to start again.
    static LIMITED: AtomicBool = AtomicBool::new(false);
    /// Whether the app does without an adapter that runs on the processor.
    static SPARES: AtomicBool = AtomicBool::new(false);
    static LATE: Mutex<Option<&'static str>> = Mutex::new(None);
    static STEPS: Mutex<(Option<Instant>, Vec<(&'static str, Duration)>)> =
        Mutex::new((None, Vec::new()));

    /// Whether the rules hold and timing starts, both from now.
    pub fn begin(rules: Rules) {
        let now = Instant::now();
        *lock(&UNTIL) = rules
            .limit
            .and_then(|l| Some((now.checked_add(l)?, l / 2)));
        LIMITED.store(rules.limit.is_some(), Ordering::Relaxed);
        SPARES.store(!rules.processor, Ordering::Relaxed);
        *lock(&STEPS) = (Some(now), Vec::new());
    }

    /// Whether to leave an adapter that runs on the processor to the software renderer. Not
    /// where the windows can show only what Direct3D draws ([`Left::Warp`]).
    pub fn spares_processor() -> bool {
        SPARES.load(Ordering::Relaxed) && !(cfg!(windows) && was_lost())
    }

    /// The steps of starting the graphics card finished so far, each with when it was,
    /// counted from `prepare`, and when that was: "instance", "adapter", "device",
    /// "pipelines".
    pub fn steps() -> (Option<Instant>, Vec<(&'static str, Duration)>) {
        lock(&STEPS).clone()
    }

    /// The step a compositor waited for when it ran out of time, if one did.
    pub fn late() -> Option<&'static str> {
        *lock(&LATE)
    }

    /// Note that `name` is done, the first time only.
    pub fn step(name: &'static str) {
        let mut s = lock(&STEPS);
        if let Some(began) = s.0 {
            if !s.1.iter().any(|(n, _)| *n == name) {
                s.1.push((name, began.elapsed()));
            }
        }
    }

    /// How often, and in how long, the device may be lost before it is given up for this run.
    const LOSSES: usize = 3;
    const WITHIN: Duration = Duration::from_secs(10 * 60);

    /// Note that a device was lost. The next compositor starts it anew; once that has not
    /// helped a few times, it makes do with what is [`Left`].
    pub fn lost() {
        WAS_LOST.store(true, Ordering::Relaxed);

        let often = too_often(&mut lock(&LOST), Instant::now());
        if often {
            give_up();
        }
    }

    /// Whether a device was lost in this run, whatever draws now.
    pub fn was_lost() -> bool {
        WAS_LOST.load(Ordering::Relaxed)
    }

    /// Whether to try again, with WARP, after a compositor could not be made: the card was
    /// lost, in windows only WARP can still draw in, and does not even start now.
    pub fn warp_instead() -> bool {
        let warp = was_lost() && left().once_lost(cfg!(windows)) == Left::Warp;
        if warp {
            give_up();
        }
        warp
    }

    fn give_up() {
        lock(&LOST).clear();

        let mut left = lock(&LEFT);
        *left = left.once_lost(cfg!(windows));
    }

    /// Whether the device, lost `now` and at `times` before, was lost too often.
    pub(super) fn too_often(times: &mut Vec<Instant>, now: Instant) -> bool {
        times.retain(|at| now.duration_since(*at) < WITHIN);
        times.push(now);
        times.len() >= LOSSES
    }

    pub fn left() -> Left {
        *lock(&LEFT)
    }

    /// When the compositor must be made by: the first of the run, or one made after a loss. The
    /// window's thread waits for it, and nothing else answers meanwhile. Taken by the
    /// compositor, so that one made later in the run, from drivers already loaded, has no limit.
    pub fn limit() -> Option<Instant> {
        let first = lock(&UNTIL).take();
        let again = || {
            (was_lost() && LIMITED.load(Ordering::Relaxed))
                .then(|| Instant::now() + AGAIN)
        };
        first
            .map(|(until, least)| until.max(Instant::now() + least))
            .or_else(again)
    }

    /// As `limit`, leaving it for the steps to come.
    fn peek() -> Option<Instant> {
        lock(&UNTIL).map(|(until, _)| until)
    }

    /// `make` on a thread of its own, waited for until `until`.
    pub fn within<T: Send + 'static>(
        until: Instant,
        make: impl FnOnce() -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("wgpu-start".into())
            .spawn(move || {
                let _ = tx.send(make());
            });
        wait(&rx, Some(until))?
    }

    /// What a thread sends on `rx`, or why it did not: it was late, or it panicked.
    pub fn received<T>(rx: &Receiver<T>) -> Result<T, Error> {
        wait(rx, peek())
    }

    fn wait<T>(rx: &Receiver<T>, until: Option<Instant>) -> Result<T, Error> {
        let got = match until {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(t) => {
                rx.recv_timeout(t.saturating_duration_since(Instant::now()))
            }
        };
        got.map_err(|e| {
            // Not WARP: wgpu finds it by asking every adapter's driver, the one that hangs
            // too. At the start the window has shown nothing yet, so the software renderer can
            // draw in it. One that a lost card drew in goes blank on Windows, but the program
            // answers again, and other windows show.
            *lock(&LEFT) = Left::Nothing;
            match e {
                RecvTimeoutError::Timeout => {
                    let at = match lock(&STEPS).1.last() {
                        None => "instance",
                        Some(("instance", _)) => "adapter",
                        Some(("adapter", _)) => "device",
                        Some(_) => "pipelines",
                    };
                    *lock(&LATE) = Some(at);
                    Error::TooSlow(at)
                }
                RecvTimeoutError::Disconnected => Error::NoAdapterFound(
                    "the thread starting the graphics card ended without it"
                        .into(),
                ),
            }
        })
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The instance `prepare` started making, and the backends it is for.
#[cfg(not(target_arch = "wasm32"))]
static EARLY: std::sync::Mutex<
    Option<(wgpu::Backends, std::sync::mpsc::Receiver<wgpu::Instance>)>,
> = std::sync::Mutex::new(None);

/// Start making the graphics instance on a thread of its own, before the window exists
/// (dizzy-spell patch). Making it loads and starts the system's graphics drivers: about half
/// of what the first frame waited for, on the main thread, while nothing else could happen.
/// The compositor takes it when it is made for the backends it asks for; otherwise it is
/// dropped and the compositor makes its own. Reads `WGPU_BACKEND` as the compositor does, so
/// call it after anything that sets it. `rules` hold from now on.
pub fn prepare(rules: Rules) {
    #[cfg(target_arch = "wasm32")]
    let _ = rules;
    #[cfg(not(target_arch = "wasm32"))]
    {
        start::begin(rules);
        let backends =
            wgpu::Backends::from_env().unwrap_or(Settings::default().backends);
        let (tx, rx) = std::sync::mpsc::channel();
        let made = std::thread::Builder::new()
            .name("wgpu-instance".into())
            .spawn(move || {
                let mut desc = instance_descriptor(backends);
                // What `new_instance_with_webgpu_detection` does outside a browser.
                desc.backends.remove(wgpu::Backends::BROWSER_WEBGPU);
                let instance = wgpu::Instance::new(&desc);
                start::step("instance");
                let _ = tx.send(instance);
            });
        if made.is_ok() {
            *EARLY.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((backends, rx));
        }
    }
}

/// The instance `prepare` made for `backends`, once it is made; an error if it is late or
/// its thread panicked.
fn early_instance(
    backends: wgpu::Backends,
) -> Result<Option<wgpu::Instance>, Error> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let early = EARLY.lock().unwrap_or_else(|e| e.into_inner()).take();
        match early {
            Some((made_for, rx)) if made_for == backends => {
                start::received(&rx).map(Some)
            }
            _ => Ok(None),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = backends;
        Ok(None)
    }
}

/// Creates a [`Compositor`] with the given [`Settings`] and window.
pub async fn new<W: compositor::Window>(
    settings: Settings,
    compatible_window: W,
    shell: Shell,
) -> Result<Compositor, Error> {
    Compositor::request(settings, Some(compatible_window), shell).await
}

/// Notes when `device` is lost: its driver was updated or reset, the card was taken out, or
/// it has no memory left (dizzy-spell patch).
///
/// wgpu leaves it to the program to notice, and panics where a frame goes on without a device:
/// upstream, the whole program ended with it. Running out of memory is handled alike, as a new
/// device starts with nothing on it; every other uncaptured error still panics.
///
/// A frame is asked for, which finds out: the thread that uploads pictures may be the one to
/// lose it, with nothing else to draw.
fn watch(device: &wgpu::Device, shell: Shell) -> Arc<AtomicBool> {
    let lost = Arc::new(AtomicBool::new(false));

    let noted = lost.clone();
    let wake = shell.clone();
    device.set_device_lost_callback(move |reason, message| {
        log::error!("The graphics card was lost ({reason:?}): {message}");
        noted.store(true, Ordering::Release);
        wake.request_redraw();
    });

    let noted = lost.clone();
    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        match error {
            wgpu::Error::OutOfMemory { .. } => {
                log::error!("The graphics card is out of memory");
                noted.store(true, Ordering::Release);
                shell.request_redraw();
            }
            // What follows from it, such as a texture that was never made.
            _ if noted.load(Ordering::Acquire) => log::error!("{error}"),
            _ => panic!("wgpu error: {error}\n"),
        }
    }));

    lost
}

/// Runs a step of drawing on a device that may be lost under it (dizzy-spell patch): `None`
/// if it was, whether before or during the step. A panic of a device that is there goes on.
fn on_device<T>(
    lost: &AtomicBool,
    step: impl FnOnce() -> T,
) -> Option<T> {
    if lost.load(Ordering::Acquire) {
        return None;
    }

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(step)) {
        Ok(done) => (!lost.load(Ordering::Acquire)).then_some(done),
        Err(_) if lost.load(Ordering::Acquire) => {
            // Text is prepared for the card with the fonts locked, which are the program's, not
            // the device's.
            graphics::text::font_system().clear_poison();
            None
        }
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Lets go of a frame's texture if drawing it unwinds, as it does when the device was lost
/// (dizzy-spell patch). wgpu keeps the texture with its surface otherwise, and on Vulkan panics
/// when the surface is dropped with it.
struct Unwound(wgpu::Texture);

impl Drop for Unwound {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.destroy();
        }
    }
}

/// Presents the given primitives with the given [`Compositor`].
pub fn present(
    renderer: &mut Renderer,
    surface: &mut wgpu::Surface<'static>,
    viewport: &Viewport,
    background_color: Color,
    on_pre_present: impl FnOnce(),
    lost: &AtomicBool,
) -> Result<(), compositor::SurfaceError> {
    match surface.get_current_texture() {
        Ok(frame) => {
            let _unwound = Unwound(frame.texture.clone());

            let view = &frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());

            let _submission = renderer.present(
                Some(background_color),
                frame.texture.format(),
                view,
                viewport,
            );

            // Lost as the frame was handed to it. Unwinding (`on_device` stops it, and no panic
            // is reported) is the one way out: wgpu panics on presenting the frame and on
            // dropping it, and a frame that is leaked keeps its window's surface, so that no
            // other can be made for the window.
            if lost.load(Ordering::Acquire) {
                std::panic::resume_unwind(Box::new("the device was lost"));
            }

            // Present the frame
            on_pre_present();
            frame.present();

            Ok(())
        }
        Err(error) => match error {
            wgpu::SurfaceError::Timeout => {
                Err(compositor::SurfaceError::Timeout)
            }
            wgpu::SurfaceError::Outdated => {
                Err(compositor::SurfaceError::Outdated)
            }
            wgpu::SurfaceError::Lost => Err(compositor::SurfaceError::Lost),
            wgpu::SurfaceError::OutOfMemory => {
                Err(compositor::SurfaceError::OutOfMemory)
            }
            wgpu::SurfaceError::Other => Err(compositor::SurfaceError::Other),
        },
    }
}

impl graphics::Compositor for Compositor {
    type Renderer = Renderer;
    type Surface = super::Surface;

    async fn with_backend(
        settings: graphics::Settings,
        _display: impl compositor::Display,
        compatible_window: impl compositor::Window + Clone,
        shell: Shell,
        backend: Option<&str>,
    ) -> Result<Self, graphics::Error> {
        match backend {
            None | Some("wgpu") => {
                let mut settings = Settings::from(settings);

                if let Some(backends) = wgpu::Backends::from_env() {
                    settings.backends = backends;
                }

                if let Some(present_mode) = settings::present_mode_from_env() {
                    settings.present_mode = present_mode;
                }

                let compositor =
                    new(settings, compatible_window.clone(), shell.clone())
                        .await;

                #[cfg(not(target_arch = "wasm32"))]
                if compositor.is_err() && start::warp_instead() {
                    return Ok(new(settings, compatible_window, shell).await?);
                }

                Ok(compositor?)
            }
            Some(backend) => Err(graphics::Error::GraphicsAdapterNotFound {
                backend: "wgpu",
                reason: error::Reason::DidNotMatch {
                    preferred_backend: backend.to_owned(),
                },
            }),
        }
    }

    fn create_renderer(&self) -> Self::Renderer {
        // What the renderer before it had on the card goes now, not at the next frame: there is
        // none while an Android app is in the background (dizzy-spell patch).
        let _ = on_device(&self.lost, || {
            self.engine.device.poll(wgpu::PollType::Poll)
        });

        Renderer::new(
            self.engine.clone(),
            self.settings.default_font,
            self.settings.default_text_size,
        )
    }

    fn create_surface<W: compositor::Window>(
        &mut self,
        window: W,
        width: u32,
        height: u32,
    ) -> Self::Surface {
        let mut surface = super::Surface::new(
            &self.instance,
            self.adapter.get_info().backend,
            window,
        );

        if width > 0 && height > 0 {
            self.configure_surface(&mut surface, width, height);
        }

        surface
    }

    fn configure_surface(
        &mut self,
        surface: &mut Self::Surface,
        width: u32,
        height: u32,
    ) {
        // On a device that is lost it does nothing; the next frame says so.
        let _ = on_device(&self.lost, || {
            surface.configure(
                &self.engine.device,
                &wgpu::SurfaceConfiguration {
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    format: self.format,
                    present_mode: self.settings.present_mode,
                    width,
                    height,
                    alpha_mode: self.alpha_mode,
                    view_formats: vec![],
                    desired_maximum_frame_latency: 1,
                },
            );
        });
    }

    fn information(&self) -> compositor::Information {
        let information = self.adapter.get_info();

        compositor::Information {
            adapter: information.name,
            backend: format!("{:?}", information.backend),
        }
    }

    fn present(
        &mut self,
        renderer: &mut Self::Renderer,
        surface: &mut Self::Surface,
        viewport: &Viewport,
        background_color: Color,
        on_pre_present: impl FnOnce(),
    ) -> Result<(), compositor::SurfaceError> {
        on_device(&self.lost, || {
            surface.back(
                &self.engine.device,
                &self.engine.queue,
                self.format,
                background_color,
                &self.lost,
            );
            present(
                renderer,
                &mut surface.raw,
                viewport,
                background_color,
                on_pre_present,
                &self.lost,
            )
        })
        .unwrap_or_else(|| {
            #[cfg(not(target_arch = "wasm32"))]
            start::lost();
            Err(compositor::SurfaceError::DeviceLost)
        })
    }

    fn screenshot(
        &mut self,
        renderer: &mut Self::Renderer,
        viewport: &Viewport,
        background_color: Color,
    ) -> Vec<u8> {
        renderer.screenshot(viewport, background_color)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A card lost now and then (a driver update a month) is started again each time; one
    /// lost over and over is given up.
    #[test]
    fn a_card_is_given_up_only_when_it_is_lost_often() {
        let start = Instant::now();
        let after = |mins: u64| start + Duration::from_secs(60 * mins);

        let mut times = Vec::new();
        for mins in [0, 9, 20, 29, 40] {
            assert!(!start::too_often(&mut times, after(mins)), "{mins}");
        }

        assert!(!start::too_often(&mut times, after(100)));
        assert!(!start::too_often(&mut times, after(101)));
        assert!(start::too_often(&mut times, after(102)));
    }

    /// Windows does not show what iced's software renderer draws in a window that the card has
    /// drawn in, so there it comes only after WARP.
    #[test]
    fn a_card_given_up_leaves_what_the_same_window_can_show() {
        use start::Left;

        assert_eq!(Left::Card.once_lost(true), Left::Warp);
        assert_eq!(Left::Warp.once_lost(true), Left::Nothing);
        assert_eq!(Left::Card.once_lost(false), Left::Nothing);
    }

    /// Of two cards the desktop's, which is named first, and one that draws with the processor
    /// only where there is nothing else.
    #[test]
    fn the_first_card_named_is_taken() {
        use wgpu::DeviceType::*;

        let taken = |named: &[wgpu::DeviceType]| {
            named.iter().copied().min_by_key(|what| after_a_card(*what))
        };
        assert_eq!(taken(&[IntegratedGpu, DiscreteGpu]), Some(IntegratedGpu));
        assert_eq!(taken(&[DiscreteGpu, IntegratedGpu]), Some(DiscreteGpu));
        assert_eq!(taken(&[Cpu, DiscreteGpu]), Some(DiscreteGpu));
        assert_eq!(taken(&[Cpu, Other]), Some(Other));
        assert_eq!(taken(&[Cpu]), Some(Cpu));
    }

    #[test]
    fn only_a_panic_on_a_lost_device_is_stopped() {
        let lost = AtomicBool::new(false);
        assert_eq!(on_device(&lost, || 1), Some(1));

        let other = std::panic::catch_unwind(|| {
            on_device(&AtomicBool::new(false), || {
                std::panic::resume_unwind(Box::new("another fault"))
            })
            .unwrap_or(0)
        });
        assert!(other.is_err());

        // Lost under a step, which then ends either way.
        let step = on_device(&lost, || -> i32 {
            lost.store(true, Ordering::Release);
            std::panic::resume_unwind(Box::new("the device was lost"))
        });
        assert_eq!(step, None);
        assert_eq!(on_device(&lost, || 1), None);
    }
}
