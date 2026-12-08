//! Draws egui into a window surface.

use std::sync::Arc;
use std::time::{Duration, Instant};

use d3d12_backend::Gpu;
use winit::window::Window;

use crate::preview::backend::PreviewImage;

/// How long to wait before redrawing when no frame could be presented.
const SURFACE_RETRY: Duration = Duration::from_millis(100);
/// How soon a frame is tried again when the preview holds the GPU's submit gate.
const SUBMIT_BUSY_RETRY: Duration = Duration::from_millis(8);

/// How long a resize that really failed to configure waits before it is tried again.
const RESIZE_BACKOFF: Duration = Duration::from_millis(250);

/// The current preview frame as egui sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewTexture {
    pub id: egui::TextureId,
    pub width: u32,
    pub height: u32,
    /// The same frame without clip effects, for the split view of the before/after comparison.
    pub original: Option<egui::TextureId>,
}


/// One window egui draws into: its surface and its egui-winit input.
struct WindowSurface {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    state: egui_winit::State,
    viewport: egui::ViewportId,
    /// A window size that could not be applied yet; retried on the next resize, Outdated status or redraw.
    wanted_size: Option<(u32, u32)>,
    /// Set after a configure that failed: the redraw retry waits until then. A new resize ignores it.
    retry_after: Option<Instant>,
}

impl WindowSurface {
    fn new(gpu: &Gpu, context: &egui::Context, window: Arc<Window>, viewport: egui::ViewportId, format: Option<wgpu::TextureFormat>) -> Result<Self, String> {
        let surface = gpu.instance.create_surface(window.clone()).map_err(|e| format!("creating the surface failed: {e}"))?;
        let capabilities = surface.get_capabilities(&gpu.adapter);
        // A non-sRGB format, because egui writes gamma-encoded colours. Every window draws with the
        // one egui renderer, so all must take the format of the main window.
        let format = match format {
            Some(format) => capabilities.formats.contains(&format).then_some(format).ok_or("the window surface lacks the main window's format")?,
            None => capabilities.formats.iter().copied().find(|f| !f.is_srgb()).ok_or("the surface has no non-sRGB format")?,
        };
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: capabilities.alpha_modes[0],
            view_formats: Vec::new(),
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        gpu.configure_surface(gpu.lock_submits(), &surface, &config)?;
        let state = egui_winit::State::new(context.clone(), viewport, window.as_ref(), Some(window.scale_factor() as f32), window.theme(), None);
        Ok(Self { window, surface, config, state, viewport, wanted_size: None, retry_after: None })
    }

    fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) -> Option<Result<(), String>> {
        if width == 0 || height == 0 {
            return None;
        }
        self.wanted_size = Some((width, height));
        self.retry_after = None;
        self.apply_wanted_size(gpu)
    }

    fn retry_resize(&mut self, gpu: &Gpu) -> Option<Result<(), String>> {
        if is_backing_off(self.retry_after, Instant::now()) {
            return None;
        }
        let result = self.apply_wanted_size(gpu);
        if let Some(result) = &result {
            self.retry_after = backoff_after(result, Instant::now());
        }
        result
    }

    /// `None` when there is no wanted size or the preview holds the submit gate; the size stays
    /// wanted, and the next redraw tries it.
    fn apply_wanted_size(&mut self, gpu: &Gpu) -> Option<Result<(), String>> {
        let (width, height) = self.wanted_size?;
        let gate = gpu.try_lock_submits()?;
        let surface = &self.surface;
        let result = apply_resize(&mut self.config, width, height, |config| gpu.configure_surface(gate, surface, config));
        if result.is_ok() {
            self.wanted_size = None;
        }
        Some(result)
    }

    /// The texture to draw into, `Ok(None)` when the window cannot take a frame now.
    fn acquire(&mut self, gpu: &Gpu) -> Result<Option<wgpu::SurfaceTexture>, String> {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture) | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => Ok(Some(texture)),
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => Ok(None),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                surface_loss_error(gpu.device_lost())?;
                // On failure the status repeats and this runs again on the retry. A wanted size
                // that is still pending is the one to configure.
                if self.apply_wanted_size(gpu).is_none() {
                    if let Some(gate) = gpu.try_lock_submits() {
                        let _ = gpu.configure_surface(gate, &self.surface, &self.config);
                    }
                }
                Ok(None)
            }
            wgpu::CurrentSurfaceTexture::Validation => Err("acquiring the surface texture failed validation".to_owned()),
        }
    }
}

/// The egui viewport of floating window `id`.
pub fn floating_viewport(id: u64) -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("gpufx-floating-window", id))
}

/// Draws egui into the main window and the floating windows. All windows share one egui context
/// and one renderer, so a texture (the preview frame, a thumbnail) shows in any of them.
pub struct Presenter {
    renderer: egui_wgpu::Renderer,
    context: egui::Context,
    main: WindowSurface,
    floating: Vec<(u64, WindowSurface)>,
    frame: Option<PreviewImage>,
    frame_texture: Option<egui::TextureId>,
    /// The texture of [`PreviewImage::original`], registered once it is first needed.
    original_texture: Option<egui::TextureId>,
}

impl Presenter {
    pub fn new(gpu: &Gpu, window: Arc<Window>) -> Result<Self, String> {
        let context = egui::Context::default();
        // The floating windows are real windows this presenter draws, not egui windows.
        context.set_embed_viewports(false);
        let main = WindowSurface::new(gpu, &context, window, egui::ViewportId::ROOT, None)?;
        let renderer = egui_wgpu::Renderer::new(&gpu.device, main.config.format, egui_wgpu::RendererOptions::default());
        Ok(Self { renderer, context, main, floating: Vec::new(), frame: None, frame_texture: None, original_texture: None })
    }

    /// Starts drawing floating window `id` into `window`.
    pub fn add_window(&mut self, gpu: &Gpu, id: u64, window: Arc<Window>) -> Result<(), String> {
        let surface = WindowSurface::new(gpu, &self.context, window, floating_viewport(id), Some(self.main.config.format))?;
        self.floating.push((id, surface));
        Ok(())
    }

    /// Stops drawing floating window `id`; the window closes when its last handle goes.
    pub fn remove_window(&mut self, id: u64) {
        self.floating.retain(|(other, _)| *other != id);
    }

    /// The floating windows drawn, by id.
    pub fn floating_windows(&self) -> impl Iterator<Item = (u64, &Window)> {
        self.floating.iter().map(|(id, surface)| (*id, surface.window.as_ref()))
    }

    /// The floating window shown as `window`, if one is.
    pub fn floating_id(&self, window: winit::window::WindowId) -> Option<u64> {
        self.floating.iter().find(|(_, surface)| surface.window.id() == window).map(|(id, _)| *id)
    }

    fn floating_mut(&mut self, id: u64) -> Option<&mut WindowSurface> {
        self.floating.iter_mut().find(|(other, _)| *other == id).map(|(_, surface)| surface)
    }

    /// Asks every window for a frame.
    pub fn request_redraw_all(&self) {
        self.main.window.request_redraw();
        for (_, surface) in &self.floating {
            surface.window.request_redraw();
        }
    }

    /// Shows `frame` from the next [`Presenter::render`] on and returns the frame it replaces.
    pub fn set_frame(&mut self, gpu: &Gpu, frame: Option<PreviewImage>) -> Option<PreviewImage> {
        if let Some(new) = &frame {
            match self.frame_texture {
                Some(id) => self.renderer.update_egui_texture_from_wgpu_texture(&gpu.device, new.image.view(), wgpu::FilterMode::Linear, id),
                None => self.frame_texture = Some(self.renderer.register_native_texture(&gpu.device, new.image.view(), wgpu::FilterMode::Linear)),
            }
            if let Some(original) = &new.original {
                match self.original_texture {
                    Some(id) => self.renderer.update_egui_texture_from_wgpu_texture(&gpu.device, original.view(), wgpu::FilterMode::Linear, id),
                    None => self.original_texture = Some(self.renderer.register_native_texture(&gpu.device, original.view(), wgpu::FilterMode::Linear)),
                }
            }
        }
        std::mem::replace(&mut self.frame, frame)
    }

    /// The frame shown now, for verification.
    pub fn frame(&self) -> Option<&PreviewImage> {
        self.frame.as_ref()
    }

    fn preview_texture(&self) -> Option<PreviewTexture> {
        let frame = self.frame.as_ref()?;
        let original = frame.original.as_ref().and(self.original_texture);
        Some(PreviewTexture { id: self.frame_texture?, width: frame.image.width(), height: frame.image.height(), original })
    }

    pub fn window(&self) -> &Window {
        &self.main.window
    }

    /// Passes an event of the main window to egui; true when egui wants a redraw.
    pub fn on_window_event(&mut self, event: &winit::event::WindowEvent) -> bool {
        self.main.state.on_window_event(&self.main.window, event).repaint
    }

    /// Passes an event of floating window `id` to egui; true when egui wants a redraw.
    pub fn on_floating_event(&mut self, id: u64, event: &winit::event::WindowEvent) -> bool {
        self.floating_mut(id).is_some_and(|surface| surface.state.on_window_event(&surface.window, event).repaint)
    }

    /// The main window (`None`) or floating window `id` lost the focus: cancels what is held. A
    /// press still waiting for the next frame goes too, or it would put a button down again after
    /// the pointer was reset.
    pub fn focus_lost(&mut self, window: Option<u64>, editor: &mut crate::editor::EditorState) {
        let surface = match window {
            None => Some(&mut self.main),
            Some(id) => self.floating_mut(id),
        };
        let Some(surface) = surface else { return };
        surface.state.egui_input_mut().events.retain(|event| !matches!(event, egui::Event::PointerButton { .. }));
        let viewport = surface.viewport;
        // The buttons egui knows are down are those of that window's viewport.
        let held = self.context.input_mut_for(viewport, |input| {
            let held = input.pointer.any_down();
            if held {
                input.pointer = egui::PointerState::default();
            }
            held
        });
        if held {
            self.context.stop_dragging();
        }
        crate::ui::focus_lost(&self.context, editor);
    }

    /// Reconfigures the main surface for a new window size. On failure the old size stays
    /// configured but the new one is kept as wanted, so the next resize, Outdated status or redraw
    /// tries it again. `None` when nothing was tried: the window is minimised, or the preview holds
    /// the submit gate and the size waits for a later redraw. Only `Some(Ok)` means the new size is
    /// in place.
    pub fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) -> Option<Result<(), String>> {
        self.main.resize(gpu, width, height)
    }

    /// [`Self::resize`] for floating window `id`.
    pub fn resize_floating(&mut self, gpu: &Gpu, id: u64, width: u32, height: u32) -> Option<Result<(), String>> {
        self.floating_mut(id)?.resize(gpu, width, height)
    }

    /// Tries the size a failed resize of the main window left wanted. `None` when there is none,
    /// when the last try failed a moment ago, or when the preview holds the submit gate. The
    /// floating windows retry theirs too; their failures only wait for the next try.
    pub fn retry_resize(&mut self, gpu: &Gpu) -> Option<Result<(), String>> {
        for (_, surface) in &mut self.floating {
            surface.retry_resize(gpu);
        }
        self.main.retry_resize(gpu)
    }

    /// Whether a resize still waits, for a busy GPU or after a failure.
    pub fn resize_pending(&self) -> bool {
        self.main.wanted_size.is_some() || self.floating.iter().any(|(_, surface)| surface.wanted_size.is_some())
    }

    /// Runs the UI, one pass for each window that can take a frame (the main window first), and
    /// presents. Returns how long egui can wait before the next frame.
    ///
    /// The submit gate is held only around each submit and present. A peek at the start skips the
    /// frame while a long holder runs, before anything that could not be undone (taking the input
    /// from egui); the surfaces are acquired and the UI run outside the gate, so the preview and
    /// the export are not held up by them.
    pub fn render(&mut self, gpu: &Gpu, mut ui: impl FnMut(&mut egui::Ui, Option<PreviewTexture>, crate::ui::Pass)) -> Result<Duration, String> {
        if gpu.try_lock_submits().is_none() {
            return Ok(SUBMIT_BUSY_RETRY);
        }
        let mut targets: Vec<(Option<u64>, wgpu::SurfaceTexture)> = Vec::new();
        if let Some(texture) = self.main.acquire(gpu)? {
            targets.push((None, texture));
        }
        for (id, surface) in &mut self.floating {
            // A floating window that fails is skipped; only the main window's failures stop the app.
            if let Ok(Some(texture)) = surface.acquire(gpu) {
                targets.push((Some(*id), texture));
            }
        }
        if targets.is_empty() {
            return Ok(SURFACE_RETRY);
        }
        let floating_ids: Vec<u64> = self.floating.iter().map(|(id, _)| *id).collect();
        let preview = self.preview_texture();
        let context = self.context.clone();
        let count = targets.len();
        // The viewports drawn this frame, and the repaint delays the last pass gave every viewport.
        // Only the drawn ones count: a window that took no frame (minimised, covered) keeps the
        // delay of its last pass, which could ask for frames without end.
        let mut drawn: Vec<egui::ViewportId> = Vec::with_capacity(count);
        let mut delays: Vec<(egui::ViewportId, Duration)> = Vec::new();
        let mut freed = Vec::new();
        for (index, (target, surface_texture)) in targets.into_iter().enumerate() {
                        let surface = match target {
                None => &mut self.main,
                Some(id) => match self.floating.iter_mut().find(|(other, _)| *other == id) {
                    Some((_, surface)) => surface,
                    None => continue,
                },
            };
            // When the main window takes no frame (minimised, covered, timed out) the floating
            // windows still draw, without a root pass: egui forgets a child viewport only after a
            // pass of its parent that did not show it, so theirs live on. The first of their passes
            // then does what belongs to the whole frame (`Pass::first`).
            let pass = crate::ui::Pass { window: target, first: index == 0, last: index + 1 == count, maximized: surface.window.is_maximized(), maximize_hovered: crate::frame_hit::maximize_hovered(&surface.window) };
            let raw_input = surface.state.take_egui_input(&surface.window);
            let mut full_output = context.run_ui(raw_input, |root| {
                if target.is_none() {
                    // Keeps the floating viewports alive in egui: a child not shown in a pass of
                    // its parent is forgotten. Their passes are run here, not by egui.
                    for id in &floating_ids {
                        root.ctx().show_viewport_deferred(floating_viewport(*id), egui::ViewportBuilder::default(), |_, _| {});
                    }
                }
                ui(root, preview, pass)
            });
            drawn.push(surface.viewport);
            delays = full_output.viewport_output.iter().map(|(id, viewport)| (*id, viewport.repaint_delay)).collect();
            surface.state.handle_platform_output(&surface.window, std::mem::take(&mut full_output.platform_output));
            let paint_jobs = context.tessellate(std::mem::take(&mut full_output.shapes), full_output.pixels_per_point);
            let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [surface.config.width, surface.config.height], pixels_per_point: full_output.pixels_per_point };
            for (id, deltas) in full_output.textures_delta.set.drain() {
                for delta in deltas {
                    self.renderer.update_texture(&gpu.device, &gpu.queue, id, &delta);
                }
            }
            freed.extend(full_output.textures_delta.free.drain());

            // The renderer has one set of buffers: each window is submitted before the next one
            // writes them.
            let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("editor egui") });
            let upload_buffers = self.renderer.update_buffers(&gpu.device, &gpu.queue, &mut encoder, &paint_jobs, &screen);
            let target_view = surface_texture.texture.create_view(&wgpu::TextureViewDescriptor::default());
            {
                let mut render_pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("editor egui pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &target_view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime();
                self.renderer.render(&mut render_pass, &paint_jobs, &screen);
            }

            let mut buffers: Vec<wgpu::CommandBuffer> = Vec::with_capacity(upload_buffers.len() + 3);
            if let Some(frame) = &self.frame {
                let mut before = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("preview frame state") });
                frame.image.record_begin_sampling(&mut before);
                if let Some(original) = &frame.original {
                    original.record_begin_sampling(&mut before);
                }
                buffers.push(before.finish());
            }
            buffers.extend(upload_buffers);
            buffers.push(encoder.finish());
            if let Some(frame) = &self.frame {
                let mut after = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("preview frame state back") });
                frame.image.record_end_sampling(&mut after);
                if let Some(original) = &frame.original {
                    original.record_end_sampling(&mut after);
                }
                buffers.push(after.finish());
            }
            // From here to the end of the present nothing returns: the acquired texture must be presented.
            let submission = gpu.submit_and_present(gpu.lock_submits(), buffers, surface_texture);
            if let Some(frame) = &mut self.frame {
                frame.last_use = Some(submission);
            }
        }

        for id in freed {
            self.renderer.free_texture(&id);
        }
        Ok(drawn_repaint_delay(&drawn, &delays))
    }
}

/// The shortest repaint delay among the viewports `drawn` this frame, from the `delays` of the last
/// pass, which hold every viewport's latest.
fn drawn_repaint_delay(drawn: &[egui::ViewportId], delays: &[(egui::ViewportId, Duration)]) -> Duration {
    delays.iter().filter(|(id, _)| drawn.contains(id)).map(|(_, delay)| *delay).min().unwrap_or(Duration::MAX)
}

/// The error for a surface that cannot be acquired on a lost device. Reconfiguring cannot help then,
/// and retrying forever would freeze the window without saying why.
fn surface_loss_error(device_lost: Option<String>) -> Result<(), String> {
    device_lost.map_or(Ok(()), |message| Err(format!("the GPU device was lost: {message}")))
}

/// When to try again after `result`: later for a configure that failed, at once otherwise.
fn backoff_after(result: &Result<(), String>, now: Instant) -> Option<Instant> {
    result.as_ref().err().map(|_| now + RESIZE_BACKOFF)
}

/// Whether a retry that waits until `until` has to wait still at `now`.
fn is_backing_off(until: Option<Instant>, now: Instant) -> bool {
    until.is_some_and(|until| now < until)
}

/// Runs `configure` with `config` at the new size and records that size only when it succeeded.
fn apply_resize(config: &mut wgpu::SurfaceConfiguration, width: u32, height: u32, configure: impl FnOnce(&wgpu::SurfaceConfiguration) -> Result<(), String>) -> Result<(), String> {
    let wanted = wgpu::SurfaceConfiguration { width, height, ..config.clone() };
    configure(&wanted)?;
    *config = wanted;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(width: u32, height: u32) -> wgpu::SurfaceConfiguration {
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: wgpu::TextureFormat::Bgra8Unorm,
            width,
            height,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: Vec::new(),
            color_space: wgpu::SurfaceColorSpace::Auto,
        }
    }

    #[test]
    fn a_surface_on_a_lost_device_is_an_error_naming_the_reason() {
        let error = surface_loss_error(Some("Destroyed: removed".to_owned())).unwrap_err();
        assert!(error.contains("device was lost") && error.contains("removed"), "{error}");
    }

    #[test]
    fn a_surface_on_a_live_device_is_retried() {
        assert_eq!(surface_loss_error(None), Ok(()));
    }

    #[test]
    fn a_failed_configure_keeps_the_old_size() {
        let mut current = config(100, 50);
        let mut asked = (0, 0);
        let result = apply_resize(&mut current, 200, 80, |c| {
            asked = (c.width, c.height);
            Err("timed out".to_owned())
        });
        assert!(result.is_err());
        assert_eq!(asked, (200, 80), "the new size was tried");
        assert_eq!((current.width, current.height), (100, 50), "the surface still has the old size");
    }

    #[test]
    fn a_failed_configure_backs_off_and_a_success_does_not() {
        let now = Instant::now();
        assert_eq!(backoff_after(&Err("timed out".to_owned()), now), Some(now + RESIZE_BACKOFF));
        assert_eq!(backoff_after(&Ok(()), now), None);
    }

    #[test]
    fn a_backoff_holds_until_its_time_and_no_backoff_never_holds() {
        let now = Instant::now();
        assert!(!is_backing_off(None, now));
        assert!(is_backing_off(Some(now + RESIZE_BACKOFF), now));
        assert!(is_backing_off(Some(now + RESIZE_BACKOFF), now + RESIZE_BACKOFF / 2));
        assert!(!is_backing_off(Some(now + RESIZE_BACKOFF), now + RESIZE_BACKOFF));
    }

    #[test]
    fn only_the_viewports_drawn_set_the_repaint_delay() {
        let floating = floating_viewport(1);
        let delays = [(egui::ViewportId::ROOT, Duration::from_secs(1)), (floating, Duration::ZERO)];
        assert_eq!(drawn_repaint_delay(&[egui::ViewportId::ROOT], &delays), Duration::from_secs(1), "a covered window's old zero delay does not keep the loop busy");
        assert_eq!(drawn_repaint_delay(&[egui::ViewportId::ROOT, floating], &delays), Duration::ZERO);
        assert_eq!(drawn_repaint_delay(&[], &delays), Duration::MAX);
    }

    #[test]
    fn a_successful_configure_records_the_new_size() {
        let mut current = config(100, 50);
        assert_eq!(apply_resize(&mut current, 200, 80, |_| Ok(())), Ok(()));
        assert_eq!((current.width, current.height), (200, 80));
    }
}
