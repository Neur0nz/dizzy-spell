//! What a window's frames are presented to (dizzy-spell patch).
//!
//! wgpu's own way on Windows is a swapchain made for the window itself, with
//! `DXGI_SCALING_STRETCH`: from each step of a resize until the next frame, Windows shows the last
//! one stretched to the window's new size, so that all in it jumps and jumps back. Here the
//! swapchain is the content of a DirectComposition visual, which shows the last frame as it is,
//! from the top left corner. Behind it is a sheet of the program's background colour, larger than
//! any window: what a larger size uncovers would else be see-through until the next frame.
//! Windows cuts both off at the window's edge in the same step as it moves that edge.

use crate::core::Color;

use std::sync::atomic::AtomicBool;

/// A window's surface.
#[allow(missing_debug_implementations)]
pub struct Surface {
    // Before the visuals: a window has one tree of them at a time, and lets go of it only when
    // nothing holds them.
    pub(super) raw: wgpu::Surface<'static>,
    #[cfg(target_os = "windows")]
    visuals: Option<windows::Visuals>,
}

impl Surface {
    pub(super) fn new(
        instance: &wgpu::Instance,
        _backend: wgpu::Backend,
        window: impl wgpu::WindowHandle + 'static,
    ) -> Self {
        #[cfg(target_os = "windows")]
        if _backend == wgpu::Backend::Dx12 {
            match windows::Visuals::new(instance, &window) {
                Ok(Some((visuals, raw))) => {
                    return Self {
                        raw,
                        visuals: Some(visuals),
                    };
                }
                Ok(None) => {}
                Err(error) => {
                    log::warn!("no visuals for the window: {error}");
                }
            }
        }

        Self {
            raw: instance.create_surface(window).expect("Create surface"),
            #[cfg(target_os = "windows")]
            visuals: None,
        }
    }

    pub(super) fn configure(
        &mut self,
        device: &wgpu::Device,
        config: &wgpu::SurfaceConfiguration,
    ) {
        self.raw.configure(device, config);

        #[cfg(target_os = "windows")]
        if let Some(visuals) = &self.visuals {
            visuals.commit();
        }
    }

    /// Has the window show `color` where no frame reaches.
    pub(super) fn back(
        &mut self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _format: wgpu::TextureFormat,
        _color: Color,
        _lost: &AtomicBool,
    ) {
        #[cfg(target_os = "windows")]
        if let Some(visuals) = &mut self.visuals {
            visuals.back(_device, _queue, _format, _color, _lost);
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows {
    use crate::core::Color;
    use crate::graphics;

    use ::windows::core::{Interface, Result};
    use ::windows::Foundation::Numerics::Matrix3x2;
    use ::windows::Win32::Foundation::HWND;
    use ::windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice2, IDCompositionDevice, IDCompositionTarget,
        IDCompositionVisual,
    };
    use wgpu::rwh::{HasWindowHandle, RawWindowHandle};

    use std::sync::atomic::{AtomicBool, Ordering};

    /// The sheet is this many pixels wide and high,
    const SIDE: u32 = 8;
    /// each drawn this large: 65,536 in all, of which the window has the middle, away from the
    /// edges.
    const SCALE: f32 = 8192.0;

    /// The window's tree of visuals: the sheet, and the frames over it.
    pub struct Visuals {
        sheet: wgpu::Surface<'static>,
        /// What the sheet was last painted with.
        painted: Option<[u8; 4]>,
        device: IDCompositionDevice,
        _target: IDCompositionTarget,
    }

    impl Visuals {
        /// The visuals of `window` and the surface of its frames. None where the environment asks
        /// for a swapchain of the window itself, by wgpu's own variable for it.
        pub fn new(
            instance: &wgpu::Instance,
            window: &impl HasWindowHandle,
        ) -> std::result::Result<
            Option<(Self, wgpu::Surface<'static>)>,
            Box<dyn std::error::Error>,
        > {
            use wgpu::wgt::Dx12SwapchainKind;

            if Dx12SwapchainKind::from_env()
                == Some(Dx12SwapchainKind::DxgiFromHwnd)
            {
                return Ok(None);
            }
            let RawWindowHandle::Win32(handle) =
                window.window_handle()?.as_raw()
            else {
                return Ok(None);
            };

            let (device, target, back, front) =
                tree(HWND(handle.hwnd.get() as *mut _))?;
            let surface = |visual: &IDCompositionVisual| {
                // The visual is a live one, and the surface keeps it so.
                let visual = wgpu::SurfaceTargetUnsafe::CompositionVisual(
                    visual.as_raw(),
                );
                unsafe { instance.create_surface_unsafe(visual) }
            };
            let frames = surface(&front)?;

            Ok(Some((
                Self {
                    sheet: surface(&back)?,
                    painted: None,
                    device,
                    _target: target,
                },
                frames,
            )))
        }

        /// Shows the visuals as they were last set up.
        pub fn commit(&self) {
            if let Err(error) = unsafe { self.device.Commit() } {
                log::warn!("the window's visuals: {error}");
            }
        }

        /// Paints the sheet with `color`, if it is not yet.
        pub fn back(
            &mut self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            format: wgpu::TextureFormat,
            color: Color,
            lost: &AtomicBool,
        ) {
            let color = Color { a: 1.0, ..color };
            if self.painted == Some(color.into_rgba8()) {
                return;
            }
            if self.painted.is_none() {
                self.sheet.configure(
                    device,
                    &wgpu::SurfaceConfiguration {
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        format,
                        present_mode: wgpu::PresentMode::Mailbox,
                        width: SIDE,
                        height: SIDE,
                        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
                        view_formats: vec![],
                        desired_maximum_frame_latency: 1,
                    },
                );
                self.commit();
            }
            // Tried again at the next frame if there is none.
            let Ok(sheet) = self.sheet.get_current_texture() else {
                return;
            };
            let view = sheet
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder = device.create_command_encoder(
                &wgpu::CommandEncoderDescriptor::default(),
            );
            let [r, g, b, a] =
                graphics::color::pack(color).components().map(f64::from);
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            }));
            let _ = queue.submit([encoder.finish()]);
            // As the compositor's `present` does with a frame.
            if lost.load(Ordering::Acquire) {
                std::panic::resume_unwind(Box::new("the device was lost"));
            }
            sheet.present();
            self.painted = Some(color.into_rgba8());
        }
    }

    /// The visuals of `window`: a device, the window's target, the sheet's and the frames'.
    fn tree(
        window: HWND,
    ) -> Result<(
        IDCompositionDevice,
        IDCompositionTarget,
        IDCompositionVisual,
        IDCompositionVisual,
    )> {
        // The pointers passed are of objects that live here.
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice2(None)?;
            let target = device.CreateTargetForHwnd(window, false)?;
            let root = device.CreateVisual()?;
            let back = device.CreateVisual()?;
            let front = device.CreateVisual()?;

            let middle = -SCALE * SIDE as f32 / 4.0;
            back.SetTransform2(&Matrix3x2 {
                M11: SCALE,
                M12: 0.0,
                M21: 0.0,
                M22: SCALE,
                M31: middle,
                M32: middle,
            })?;
            root.AddVisual(&back, true, None)?;
            root.AddVisual(&front, true, &back)?;
            target.SetRoot(&root)?;

            Ok((device, target, back, front))
        }
    }
}
