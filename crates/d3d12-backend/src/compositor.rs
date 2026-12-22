//! Compositing with gpufx on the shared D3D12 device.
//!
//! Every image is a raw `R8G8B8A8_UNORM` D3D12 resource with its own fence, in COMMON between
//! users, so every step is one `process_d3d12` call and gpufx orders the GPU work with the fences.
//! Decoded frames go through a `scale|effects...` graph per clip; transitions and track compositing
//! are graphs on those images. The CPU waits only when reading the finished image.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use engine::render::{CensorRegion, ClipCache, ClipKey, Compositor, Decoder, FrameContext, RenderError};
use engine::{CensorMode, EffectRegion, PlacedRect, RegionShape};
use engine::schedule::{ClipClock, Progress};
use engine::{is_image_source, text_raster_scale, Clip, ClipMatte, ClipTransform, MatteModel, Effect as ProjectEffect, TextContent, Time, TICKS_PER_SECOND};
use gpufx_core::d3d12::D3d12Frame;
use gpufx_core::{ColorInfo, Effect, EffectGraph, FrameInfo, GpuContext, Package, PixelFormat};
use serde_json::{Map, Value};
use wgpu::hal::{self, api::Dx12, CommandEncoder as _};
use windows::core::Interface;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12Fence, ID3D12Resource, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
    D3D12_MEMORY_POOL_UNKNOWN, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON,
    D3D12_TEXTURE_LAYOUT_UNKNOWN,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

use crate::alpha_merge::{alpha_matte_effect, matte_alpha_effect, restore_alpha_effect};
use crate::decoder::{DecodedFrame, PublishClock, ReverseDecoder, SequentialDecoder};
use crate::gpu::Gpu;
use crate::matte::{find_matting_model, matte_texture, MatteCache, MatteKey, MatteShaper, MATTE_CACHE_BYTES};
use crate::packages::{CLIP_DURATION, CLIP_TIME};
use crate::paths::ProjectPaths;
use crate::crop_rect::crop_rect_effect;
use crate::pinned_place::{pin_params, pinned_place_effect};
use crate::rotated_place::rotated_place_effect;
use crate::censor_mix::censor_mix_effect;
use crate::still::{aligned_rows, premultiplied_still, read_animation, read_still, AnimatedPicture, StillPicture};
use gpufx_text::TextRasterizer;
use sha2::{Digest, Sha256};

const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const MAX_SPARE_IMAGES: usize = 3;
/// Whether `path` opens and gives its first bytes now.
fn readable(path: &Path) -> bool {
    use std::io::Read;
    std::fs::File::open(path).and_then(|mut file| file.read(&mut [0u8; 16])).is_ok()
}

/// The longest [`Image::upload`] waits for the GPU to take a picture.
const STILL_UPLOAD_TIMEOUT: Duration = Duration::from_secs(10);

/// How much GPU memory stills may keep for reuse: what is on no clip is let go first.
const STILL_CACHE_BYTES: u64 = 1 << 30;
/// How many text sizes are remembered before the list starts over; each is a few dozen bytes.
const MAX_TEXT_SIZES: usize = 4096;

/// The output height the boxes of [`measure_text_box`] are measured for.
const MEASURE_HEIGHT: u32 = 1080;

/// The box of `text` at scale 1 in parts of the height it is laid out for (see
/// [`engine::layer_render::TextMeasure`]), kept by the text. The font is the one the text names,
/// not resolved from the project folder or a font pack (tạm, chờ user duyệt: such a text is
/// measured with the default font).
pub fn measure_text_box(text: &TextContent) -> Option<[f64; 2]> {
    static BOXES: std::sync::OnceLock<Mutex<HashMap<String, [f64; 2]>>> = std::sync::OnceLock::new();
    let key = serde_json::to_string(text).ok()?;
    let boxes = BOXES.get_or_init(Mutex::default);
    if let Some(found) = boxes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) {
        return Some(*found);
    }
    let rasterizer = gpufx_text::shared();
    let (width, height) = rasterizer.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).measure(text, MEASURE_HEIGHT, 1.0);
    if width == 0 || height == 0 {
        return None;
    }
    let found = [f64::from(width) / f64::from(MEASURE_HEIGHT), f64::from(height) / f64::from(MEASURE_HEIGHT)];
    let mut boxes = boxes.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if boxes.len() >= MAX_TEXT_SIZES {
        boxes.clear();
    }
    boxes.insert(key, found);
    Some(found)
}

/// The shape of the picture of `source` (width over height as shown) resolved with `paths`, for
/// the frame of a video or sticker layer whose content pushes it out (see
/// [`engine::layer_render::SourceAspects`]). Probes the file's header on the CPU, so it works
/// without a GPU (the editor's overlay, `--mcp-headless`). A measure is kept by the resolved path,
/// its size and its modification time, so a file changed on disk is measured again; a failure is
/// never kept, and says why.
pub fn measure_source_aspect(paths: &ProjectPaths, source: &str) -> Result<f64, String> {
    let path = paths.source_path(source);
    if let Some(problem) = paths.asset_problem(source) {
        return Err(problem.to_string());
    }
    measure_picture_aspect(&path, engine::is_image_source(source))
}

/// [`measure_source_aspect`] of the file at `path`, a still picture when `image`.
pub fn measure_picture_aspect(path: &Path, image: bool) -> Result<f64, String> {
    static ASPECTS: std::sync::OnceLock<Mutex<HashMap<(PathBuf, u64, Option<SystemTime>), f64>>> = std::sync::OnceLock::new();
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    let aspects = ASPECTS.get_or_init(Mutex::default);
    if let Some(found) = aspects.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) {
        return Ok(*found);
    }
    let found = if image {
        let (w, h) = crate::still::still_dimensions(path)?;
        if w == 0 || h == 0 {
            return Err(format!("{}: the picture is {w} x {h}", path.display()));
        }
        f64::from(w) / f64::from(h)
    } else {
        crate::probe::probe_video_format(path)?.aspect
    };
    if !(found.is_finite() && found > 0.0) {
        return Err(format!("{}: its shape {found} is not a width over height", path.display()));
    }
    let mut aspects = aspects.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if aspects.len() >= MAX_TEXT_SIZES {
        aspects.clear();
    }
    aspects.insert(key, found);
    Ok(found)
}

/// The side of the images a graph is tried on, to see what it does with alpha.
const ALPHA_PROBE_SIDE: u32 = 16;

/// A free pool image unused for this many frames is destroyed. Steady playback reuses its
/// images every frame, so only images of a passed peak (a transition, a busier stretch) go.
const IMAGE_IDLE_FRAMES: u64 = 120;
/// A clip or transition graph unused for this many frames is dropped: its clip is gone from
/// the project or far from the playhead.
const GRAPH_IDLE_FRAMES: u64 = 120;

/// How many transparent images of other sizes than the output are kept at most: a layer canvas
/// being scaled asks for a new size often (see [`D3d12Compositor::forget_transparent`]).
const MAX_SIZED_TRANSPARENT: usize = 2;

/// A parameter of a package measured in pixels: a number whose description says "pixels"
/// (tạm, chờ user duyệt: packages declare no unit).
#[derive(Debug, Clone, PartialEq)]
struct PixelParam {
    name: String,
    int: bool,
    default: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
}

/// The parameters of `manifest` measured in pixels ([`PixelParam`]).
fn pixel_params_of(manifest: &gpufx_core::Manifest) -> Vec<PixelParam> {
    use gpufx_core::manifest::ParamType;
    manifest
        .params
        .iter()
        .filter(|param| matches!(param.kind, ParamType::Float | ParamType::Int) && param.description.to_lowercase().contains("pixels"))
        .map(|param| PixelParam { name: param.name.clone(), int: matches!(param.kind, ParamType::Int), default: param.default.as_ref().and_then(Value::as_f64), min: param.min, max: param.max })
        .collect()
}

/// `params` with each of `pixels` (its value, else its default) times `factor`, rounded for a
/// whole number and kept within the bounds the package declares.
fn scale_pixel_params(params: &mut Map<String, Value>, pixels: &[PixelParam], factor: f64) {
    for param in pixels {
        let Some(value) = params.get(&param.name).map_or(param.default, Value::as_f64) else { continue };
        let mut scaled = value * factor;
        if param.int {
            scaled = scaled.round();
        }
        if let Some(max) = param.max {
            scaled = scaled.min(max);
        }
        if let Some(min) = param.min {
            scaled = scaled.max(min);
        }
        let number = if param.int { serde_json::Number::from(scaled as i64) } else { serde_json::Number::from_f64(scaled).unwrap_or_else(|| serde_json::Number::from(0)) };
        params.insert(param.name.clone(), Value::Number(number));
    }
}

/// The images of the pool, by stable index. A slot whose image was destroyed stays empty
/// until an acquire needs a new image, so indices handed out never move.
struct ImageSlots<T> {
    slots: Vec<Option<T>>,
    /// The frame each slot was last acquired in.
    last_used: Vec<u64>,
    /// Slots holding an idle image, the last released on top.
    free: Vec<usize>,
    /// Slots whose image was destroyed.
    empty: Vec<usize>,
    frame: u64,
}

impl<T> Default for ImageSlots<T> {
    fn default() -> Self {
        Self { slots: Vec::new(), last_used: Vec::new(), free: Vec::new(), empty: Vec::new(), frame: 0 }
    }
}

impl<T> ImageSlots<T> {
    /// An idle image, else a new one from `create`, in an empty slot when there is one.
    #[cfg(test)]
    fn acquire<E>(&mut self, create: impl FnOnce() -> Result<T, E>) -> Result<usize, E> {
        self.acquire_fitting(|_| true, create)
    }

    /// An idle image that `fits` takes (the last released first), else a new one from `create`,
    /// in an empty slot when there is one. Images of other sizes stay idle for their own canvases.
    fn acquire_fitting<E>(&mut self, fits: impl Fn(&T) -> bool, create: impl FnOnce() -> Result<T, E>) -> Result<usize, E> {
        let found = self.free.iter().rposition(|&index| self.slots[index].as_ref().is_some_and(&fits));
        let index = match found.map(|at| self.free.remove(at)) {
            Some(index) => index,
            None => {
                let image = create()?;
                match self.empty.pop() {
                    Some(index) => {
                        self.slots[index] = Some(image);
                        index
                    }
                    None => self.push(image),
                }
            }
        };
        self.last_used[index] = self.frame;
        Ok(index)
    }

    /// Adds an image in use, outside the free list.
    fn push(&mut self, image: T) -> usize {
        self.slots.push(Some(image));
        self.last_used.push(self.frame);
        self.slots.len() - 1
    }

    fn release(&mut self, index: usize) {
        self.free.push(index);
    }

    /// Counts a frame and destroys the free images unused for more than `idle_frames` frames
    /// that `can_drop` allows (no GPU work left on them). An image acquired within the window
    /// stays, so the pool never shrinks below what the window peaked at.
    fn end_frame(&mut self, idle_frames: u64, can_drop: impl Fn(&T) -> bool) {
        self.frame += 1;
        let frame = self.frame;
        let last_used = std::mem::take(&mut self.last_used);
        self.drop_free(|index| frame - last_used[index] > idle_frames, can_drop);
        self.last_used = last_used;
    }

    /// Destroys every free image that `can_drop` allows.
    fn trim(&mut self, can_drop: impl Fn(&T) -> bool) {
        self.drop_free(|_| true, can_drop);
    }

    fn drop_free(&mut self, old: impl Fn(usize) -> bool, can_drop: impl Fn(&T) -> bool) {
        let (slots, empty) = (&mut self.slots, &mut self.empty);
        self.free.retain(|&index| {
            let gone = old(index) && slots[index].as_ref().is_some_and(&can_drop);
            if gone {
                slots[index] = None;
                empty.push(index);
            }
            !gone
        });
    }

    /// How many images exist, in use or idle.
    fn live(&self) -> usize {
        self.slots.len() - self.empty.len()
    }
}

impl<T> std::ops::Index<usize> for ImageSlots<T> {
    type Output = T;
    fn index(&self, index: usize) -> &T {
        self.slots[index].as_ref().expect("a live image")
    }
}

impl<T> std::ops::IndexMut<usize> for ImageSlots<T> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        self.slots[index].as_mut().expect("a live image")
    }
}

/// An index into the image pool, or [`BLANK_IMAGE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageId(usize);

/// The image of a frame no clip covers; it has no texture.
const BLANK_IMAGE: ImageId = ImageId(usize::MAX);

struct Image {
    resource: ID3D12Resource,
    fence: ID3D12Fence,
    fence_value: u64,
    barrier_texture: hal::dx12::Texture,
    copy_source: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    /// The colours in the texture are multiplied by the alpha, as what [`D3d12Compositor::place`] writes.
    premultiplied: bool,
}

fn import_texture(gpu: &Gpu, resource: &ID3D12Resource, size: wgpu::Extent3d, usage: wgpu::TextureUsages, state: wgpu::TextureUses) -> wgpu::Texture {
    let hal_texture = unsafe { hal::dx12::Device::texture_from_raw(resource.clone(), OUTPUT_FORMAT, wgpu::TextureDimension::D2, size, 1, 1) };
    // SAFETY: the resource is valid and stays alive through the clones held by the wrappers.
    // Each use is bracketed by `record_transition` into the `state` declared here.
    unsafe {
        gpu.device.create_texture_from_hal::<Dx12>(
            hal_texture,
            &wgpu::TextureDescriptor {
                label: Some("gpufx-render image"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OUTPUT_FORMAT,
                usage,
                view_formats: &[],
            },
            state,
        )
    }
}

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d { width, height, depth_or_array_layers: 1 }
}

impl Image {
    fn create(gpu: &Gpu, width: u32, height: u32) -> Result<Self, String> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
        };
        let description = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let device = gpu.raw_device();
        let mut created: Option<ID3D12Resource> = None;
        // SAFETY: the descriptions are valid and outlive the calls; `created` receives the resource.
        let fence: ID3D12Fence = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &description, D3D12_RESOURCE_STATE_COMMON, None, &mut created).map_err(|e| format!("creating an image failed: {e}"))?;
            device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| format!("creating an image fence failed: {e}"))?
        };
        let resource = created.ok_or("CreateCommittedResource returned no resource")?;
        let size = extent(width, height);
        let copy_source = import_texture(gpu, &resource, size, wgpu::TextureUsages::COPY_SRC, wgpu::TextureUses::COPY_SRC);
        let display = import_texture(gpu, &resource, size, wgpu::TextureUsages::TEXTURE_BINDING, wgpu::TextureUses::RESOURCE);
        let view = display.create_view(&wgpu::TextureViewDescriptor::default());
        // SAFETY: the resource is valid and this wrapper only records barriers on it.
        let barrier_texture = unsafe { hal::dx12::Device::texture_from_raw(resource.clone(), OUTPUT_FORMAT, wgpu::TextureDimension::D2, size, 1, 1) };
        Ok(Self { resource, fence, fence_value: 0, barrier_texture, copy_source, view, width, height, premultiplied: false })
    }

    /// Makes an image of `picture` on the GPU and waits until it is there, at most
    /// [`STILL_UPLOAD_TIMEOUT`], so a stuck GPU does not hold preview or closing forever.
    fn upload(gpu: &Gpu, picture: &StillPicture) -> Result<Self, String> {
        let (width, height) = (picture.width, picture.height);
        let image = Self::create(gpu, width, height)?;
        let size = extent(width, height);
        let target = import_texture(gpu, &image.resource, size, wgpu::TextureUsages::COPY_DST, wgpu::TextureUses::COPY_DST);
        let row_bytes = width * 4;
        let aligned_row = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let bytes = aligned_rows(&picture.rgba, row_bytes as usize, aligned_row as usize);
        let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor { label: Some("still upload"), size: bytes.len() as u64, usage: wgpu::BufferUsages::COPY_SRC, mapped_at_creation: true });
        staging.slice(..).get_mapped_range_mut().map_err(|e| format!("mapping the upload buffer failed: {e}"))?.copy_from_slice(&bytes);
        staging.unmap();
        let mut before = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("still upload state") });
        image.record_transition(&mut before, wgpu::TextureUses::COPY_DST, false);
        let mut copy = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("still upload") });
        copy.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo { buffer: &staging, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(aligned_row), rows_per_image: Some(height) } },
            wgpu::TexelCopyTextureInfo { texture: &target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            size,
        );
        let mut after = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("still upload state back") });
        image.record_transition(&mut after, wgpu::TextureUses::COPY_DST, true);
        let submission = {
            let _gate = gpu.lock_submits();
            gpu.queue.submit([before.finish(), copy.finish(), after.finish()])
        };
        if let Err(e) = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(STILL_UPLOAD_TIMEOUT) }) {
            // The copy may still run on the GPU: releasing the resource it writes would remove the
            // device. It is let go of without being released, a leak only on a GPU stuck this long.
            std::mem::forget(image);
            return Err(format!("waiting for the GPU to upload a picture failed: {e}"));
        }
        gpu.check_errors()?;
        Ok(image)
    }

    fn frame(&self) -> D3d12Frame {
        D3d12Frame {
            format: PixelFormat::Rgba,
            width: self.width,
            height: self.height,
            resource: self.resource.as_raw().cast(),
            subresource: 0,
            fence: self.fence.as_raw().cast(),
            fence_value: self.fence_value,
            color: ColorInfo::default(),
        }
    }

    /// The frame of this image as the top of a composite: what is premultiplied must say so.
    fn composited_top(&self) -> D3d12Frame {
        let mut frame = self.frame();
        frame.color.premultiplied = self.premultiplied;
        frame
    }

    /// Records the barrier between COMMON (where gpufx leaves and expects the resource) and `state`.
    fn record_transition(&self, encoder: &mut wgpu::CommandEncoder, state: wgpu::TextureUses, to_common: bool) {
        let (from, to) = if to_common { (state, wgpu::TextureUses::UNINITIALIZED) } else { (wgpu::TextureUses::UNINITIALIZED, state) };
        // SAFETY: the texture is valid; the caller waited for the image's fence, so nothing else
        // uses the resource, and the wrapper declares `state` around these barriers.
        unsafe {
            encoder.as_hal_mut::<Dx12, _, _>(|raw| {
                if let Some(raw) = raw {
                    raw.transition_textures(std::iter::once(hal::TextureBarrier {
                        texture: &self.barrier_texture,
                        range: wgpu::ImageSubresourceRange::default(),
                        usage: hal::StateTransition { from, to },
                    }));
                }
            });
        }
    }

    /// Whether the GPU reached the fence of the last write to the image. Reads of it as a graph input
    /// do not raise that fence, so a read may still be running: freeing it stays safe only because
    /// the wgpu wrappers keep the resource alive until their submission finishes.
    fn idle(&self) -> bool {
        // SAFETY: reading the completed value of a live fence.
        (unsafe { self.fence.GetCompletedValue() }) >= self.fence_value
    }

    fn wait(&self) -> Result<(), String> {
        // SAFETY: a null event makes SetEventOnCompletion block until the value is reached.
        unsafe { self.fence.SetEventOnCompletion(self.fence_value, HANDLE::default()) }.map_err(|e| format!("image fence wait failed: {e}"))
    }

    /// Copies the image, whose fence has been waited for, into `rgba` as tight RGBA8 rows.
    fn read_rgba(&self, gpu: &Gpu, buffer: &wgpu::Buffer, rgba: &mut Vec<u8>) -> Result<(), String> {
        let (width, height) = (self.width as usize, self.height as usize);
        let row_bytes = self.width * 4;
        let aligned_row = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let mut before = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("read-back state") });
        self.record_transition(&mut before, wgpu::TextureUses::COPY_SRC, false);
        let mut copy = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("read-back") });
        copy.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &self.copy_source, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(aligned_row), rows_per_image: Some(self.height) } },
            extent(self.width, self.height),
        );
        let mut after = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("read-back state back") });
        self.record_transition(&mut after, wgpu::TextureUses::COPY_SRC, true);
        let submission = {
            let _gate = gpu.lock_submits();
            gpu.queue.submit([before.finish(), copy.finish(), after.finish()])
        };
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: None }).map_err(|e| format!("waiting for the GPU failed: {e}"))?;
        rgba.clear();
        {
            let mapped = slice.get_mapped_range().map_err(|e| format!("mapping the read-back buffer failed: {e}"))?;
            rgba.reserve(width * height * 4);
            for row in mapped.chunks_exact(aligned_row as usize) {
                rgba.extend_from_slice(&row[..row_bytes as usize]);
            }
        }
        buffer.unmap();
        Ok(())
    }
}

fn readback_buffer(gpu: &Gpu, width: u32, height: u32) -> wgpu::Buffer {
    let aligned_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gpufx-render read-back"),
        size: u64::from(aligned_row) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

/// A finished composited image detached from the compositor's pool. The GPU work on it is done, and
/// it is in COMMON between uses. Give it back with [`D3d12Compositor::recycle`] once the GPU has
/// finished every use of it, or drop it.
pub struct SharedImage {
    image: Image,
}

impl SharedImage {
    pub fn width(&self) -> u32 {
        self.image.width
    }

    pub fn height(&self) -> u32 {
        self.image.height
    }

    /// The shader-readable view of the image.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.image.view
    }

    /// Records the barrier that makes the image readable by shaders.
    pub fn record_begin_sampling(&self, encoder: &mut wgpu::CommandEncoder) {
        self.image.record_transition(encoder, wgpu::TextureUses::RESOURCE, false);
    }

    /// Records the barrier that returns the image to COMMON, after sampling.
    pub fn record_end_sampling(&self, encoder: &mut wgpu::CommandEncoder) {
        self.image.record_transition(encoder, wgpu::TextureUses::RESOURCE, true);
    }

    /// Reads the image back as tight RGBA8 rows. For verification.
    pub fn read_rgba(&self, gpu: &Gpu) -> Result<Vec<u8>, String> {
        let buffer = readback_buffer(gpu, self.image.width, self.image.height);
        let mut rgba = Vec::new();
        self.image.read_rgba(gpu, &buffer, &mut rgba)?;
        Ok(rgba)
    }
}

fn decoded_input(frame: &DecodedFrame) -> Result<D3d12Frame, String> {
    Ok(D3d12Frame {
        format: frame.pixel_format(),
        width: frame.width(),
        height: frame.height(),
        resource: frame.texture_ptr(),
        subresource: frame.subresource_index(),
        fence: frame.fence_ptr(),
        fence_value: frame.fence_value(),
        color: frame.color_info()?,
    })
}

/// A still on the GPU, shared by every clip that shows it. The GPU only ever reads it; the fence
/// value goes up with each read, like the transparent image's.
pub struct StillImage {
    /// The file and its size and time, for an image file: names the picture in the matte cache.
    origin: Option<Arc<str>>,
    image: Image,
    fence_value: AtomicU64,
    /// Width over height of the picture without its margin.
    aspect: f64,
    has_alpha: bool,
    /// What the picture has past its middle on each side, as parts of the middle's width and
    /// height: a frame of a moving text grown so its units fit (see [`gpufx_text::TextImage::margin`]).
    /// The middle is placed where the still text would be.
    margin: (f64, f64),
}

impl StillImage {
    fn input(&self) -> D3d12Frame {
        let mut frame = self.image.frame();
        frame.fence_value = self.fence_value.load(Ordering::Relaxed);
        frame
    }
}

/// A picture to composite: a decoded video frame, or a still, the same at any time.
pub enum SourceFrame {
    Video(DecodedFrame),
    Still(Arc<StillImage>),
    /// A step of a karaoke text not drawn yet. The compositor draws it, through its still cache,
    /// before it reads the frame (see [`D3d12Compositor::resolve_frame`]). `time` is the source
    /// time of the frame, which `scale` mode draws its words at.
    Step { steps: Arc<KaraokeSteps>, step: usize, time: Time },
    /// A frame of a text whose characters move one by one, not drawn yet; drawn with the poses of
    /// its units at the clip's clock (see [`D3d12Compositor::resolve_frame`]).
    Units(Arc<MovingText>),
    /// A frame of an animated picture not uploaded yet (see [`D3d12Compositor::resolve_frame`]).
    Animated { animation: Arc<AnimatedStill>, index: usize },
    /// The picture of the tracks below an adjustment clip, read as the clip's frame (see
    /// [`D3d12Compositor::adjust_impl`]). Opaque, at the project size.
    Canvas(D3d12Frame),
    /// A canvas placed as a whole, read as the clip's frame (see
    /// [`D3d12Compositor::place_canvas`]): at the project size, with transparency.
    Layers(D3d12Frame),
}

/// An animated picture, such as an animated WebP sticker. Its decoded frames are on the CPU,
/// shared by every clip of the file while one is open; a frame goes to the GPU when it is shown
/// and never into the still cache, where a frame each few hundredths of a second would push out
/// the pictures of other clips. The last one uploaded is kept for the frames that still show it.
pub struct AnimatedStill {
    picture: Arc<AnimatedPicture>,
    /// The file and its size and time, as [`StillImage::origin`] has for a still.
    origin: Arc<str>,
    shown: Mutex<Option<(usize, Arc<StillImage>)>>,
}

/// A text whose characters move one by one. Its frames never go into the still cache: each would
/// be used for one frame and push out the pictures of other clips. The last one drawn is kept here
/// for a pose held over several frames, so a clip holds at most two pictures (that one and the one
/// a frame still shows); once its units rest the text is the still picture, from the cache.
pub struct MovingText {
    clip: Clip,
    /// The key of the poses and scale of the last frame drawn, and its picture.
    shown: Mutex<Option<(String, Arc<StillImage>)>>,
}

/// The steps of a karaoke text: the step at `times[i]` is step `i + 1`, and the time before the
/// first is step 0 (see [`engine::karaoke::step_at`]). Their pictures are drawn when shown and
/// kept by the still cache only, so the cache can let them go; `shown` remembers the last one
/// without keeping it.
///
/// In `scale` mode a word grows and shrinks between steps, so while any word is not at its own
/// size the picture is drawn per frame, outside the still cache as a [`MovingText`] is, and the
/// last one is kept in `scaled` for a scale held over several frames.
pub struct KaraokeSteps {
    clip: Clip,
    words: Vec<engine::KaraokeWord>,
    times: Vec<Time>,
    shown: Mutex<Option<(usize, Weak<StillImage>)>>,
    /// The key of the step and word scales of the last scaled picture, and that picture.
    scaled: Mutex<Option<(String, Arc<StillImage>)>>,
}

impl SourceFrame {
    fn input(&self) -> Result<D3d12Frame, String> {
        match self {
            Self::Video(frame) => decoded_input(frame),
            Self::Still(still) => Ok(still.input()),
            Self::Step { .. } => Err("a karaoke step was read before it was drawn".to_owned()),
            Self::Units(_) => Err("a text frame was read before it was drawn".to_owned()),
            Self::Animated { .. } => Err("an animated frame was read before it was uploaded".to_owned()),
            Self::Canvas(frame) | Self::Layers(frame) => Ok(frame.clone()),
        }
    }

    fn display_aspect(&self) -> f64 {
        match self {
            Self::Video(frame) => frame.display_aspect(),
            Self::Still(still) => still.aspect,
            Self::Step { .. } | Self::Units(_) => 1.0,
            Self::Animated { animation, .. } => animation.picture.frames[0].aspect(),
            Self::Canvas(frame) | Self::Layers(frame) => f64::from(frame.width) / f64::from(frame.height.max(1)),
        }
    }

    /// Clockwise quarter turns that show the picture upright (a phone video's rotation).
    fn turns(&self) -> u8 {
        match self {
            Self::Video(frame) => frame.turns(),
            _ => 0,
        }
    }

    /// See [`StillImage::margin`]; none for any other picture.
    fn margin(&self) -> (f64, f64) {
        match self {
            Self::Still(still) => still.margin,
            _ => (0.0, 0.0),
        }
    }

    fn raise_fence_value(&mut self, value: u64) {
        match self {
            Self::Video(frame) => frame.raise_fence_value(value),
            Self::Still(still) => {
                still.fence_value.fetch_max(value, Ordering::Relaxed);
            }
            Self::Canvas(frame) | Self::Layers(frame) => frame.fence_value = frame.fence_value.max(value),
            Self::Step { .. } | Self::Units(_) | Self::Animated { .. } => {}
        }
    }

    /// Whether the picture has see-through parts, so even a whole frame of it needs placing.
    fn has_alpha(&self) -> bool {
        matches!(self, Self::Still(still) if still.has_alpha) || matches!(self, Self::Layers(_))
    }

    fn is_still(&self) -> bool {
        matches!(self, Self::Still(_) | Self::Step { .. } | Self::Units(_) | Self::Animated { .. } | Self::Canvas(_) | Self::Layers(_))
    }
}

/// What a clip reads its pictures from.
pub enum SourceDecoder {
    Video(SequentialDecoder),
    /// A clip that plays backwards.
    Reversed(ReverseDecoder),
    Still(Arc<StillImage>),
    /// A karaoke text, a picture per step.
    Steps(Arc<KaraokeSteps>),
    /// A text whose characters move one by one, a picture per frame while they move.
    Units(Arc<MovingText>),
    /// An animated picture, a frame chosen by the time in the clip, looping.
    Animated(Arc<AnimatedStill>),
}

impl Decoder for SourceDecoder {
    type Frame = SourceFrame;

    fn frame_at(&mut self, time: Time) -> Result<SourceFrame, RenderError> {
        match self {
            Self::Video(decoder) => {
                let mut frame = decoder.frame_at(time)?;
                frame.origin = Some(Arc::from(decoder.path()));
                Ok(SourceFrame::Video(frame))
            }
            Self::Reversed(decoder) => {
                let mut frame = decoder.frame_at(time)?;
                frame.origin = Some(Arc::from(decoder.path()));
                Ok(SourceFrame::Video(frame))
            }
            Self::Still(still) => Ok(SourceFrame::Still(still.clone())),
            Self::Steps(steps) => {
                let step = engine::karaoke::step_at(&steps.times, time);
                // In `scale` mode a word off its own size is drawn per frame; with every word at
                // its size the step is the same picture as in any other mode.
                if let Some(text) = steps.clip.text.as_ref().filter(|text| text.karaoke.as_ref().is_some_and(engine::TextKaraoke::scales)) {
                    if engine::karaoke::word_scales(text, &steps.words, time).iter().any(|scale| *scale != 1.0) {
                        return Ok(SourceFrame::Step { steps: steps.clone(), step, time });
                    }
                }
                let shown = steps.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().filter(|(shown, _)| *shown == step).and_then(|(_, still)| still.upgrade());
                Ok(shown.map_or_else(|| SourceFrame::Step { steps: steps.clone(), step, time }, SourceFrame::Still))
            }
            Self::Units(moving) => Ok(SourceFrame::Units(moving.clone())),
            Self::Animated(animation) => {
                let index = animation.picture.frame_index_at(time.ticks());
                let shown = animation.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().filter(|(shown, _)| *shown == index).map(|(_, still)| still.clone());
                Ok(shown.map_or_else(|| SourceFrame::Animated { animation: animation.clone(), index }, SourceFrame::Still))
            }
        }
    }

    fn wait_idle(&mut self) -> Result<(), RenderError> {
        match self {
            Self::Video(decoder) => decoder.wait_idle(),
            Self::Reversed(decoder) => decoder.wait_idle(),
            Self::Still(_) | Self::Steps(_) | Self::Units(_) | Self::Animated(_) => Ok(()),
        }
    }
}

/// `rect`, the place of a picture's middle, grown by `margin` (parts of its width and height) on
/// each side around the same middle: the place of the whole picture.
fn with_margin(rect: engine::PlacedRect, margin: (f64, f64)) -> engine::PlacedRect {
    if margin == (0.0, 0.0) {
        return rect;
    }
    let (grow_x, grow_y) = (rect.width * margin.0, rect.height * margin.1);
    engine::PlacedRect { x: rect.x - grow_x, y: rect.y - grow_y, width: rect.width + 2.0 * grow_x, height: rect.height + 2.0 * grow_y }
}

/// The poses of the units of a text on one frame, by kind of unit.
type UnitPoses = (engine::TextUnit, Vec<engine::AnimationPose>);

/// A key of `poses`, each number to four decimals: poses that agree that far (a hundredth of a pixel
/// on a 100 pixel font) are the same picture, so a held pose is drawn once.
fn poses_key(poses: &[UnitPoses]) -> String {
    let mut key = String::new();
    for (unit, poses) in poses {
        key.push_str(unit.name());
        for pose in poses {
            let p = [pose.dx, pose.dy, pose.scale, pose.scale_x, pose.scale_y, pose.rotation / 100.0, pose.opacity];
            for value in p {
                key.push_str(&format!(" {:.4}", value));
            }
            key.push(';');
        }
    }
    key
}

/// What a kept still was made from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum StillKey {
    /// An image file.
    File(PathBuf),
    /// A text, by the SHA-256 of its JSON, rasterized for an output this many pixels tall at this
    /// scale (the bits of the `f32`).
    Text { digest: [u8; 32], output_height: u32, scale: u32 },
}

/// A still kept for the next clip that shows the file.
struct CachedStill {
    stamp: (u64, Option<SystemTime>),
    still: Arc<StillImage>,
    bytes: u64,
    last_used: u64,
}

/// The numbers of a parameter value, or `None` for text, which is set through its own call.
fn param_numbers(value: &Value) -> Result<Option<Vec<f64>>, String> {
    match value {
        Value::Number(n) => n.as_f64().map(|v| Some(vec![v])).ok_or_else(|| format!("not a number: {n}")),
        Value::Bool(b) => Ok(Some(vec![f64::from(u8::from(*b))])),
        Value::String(_) => Ok(None),
        Value::Array(items) => items.iter().map(Value::as_f64).collect::<Option<Vec<f64>>>().map(Some).ok_or_else(|| "array items must be numbers".to_owned()),
        other => Err(format!("unsupported value {other}")),
    }
}

/// Sets the static `params` of a project entry on `effect`. `skip` names parameters set later.
fn apply_params(effect: &mut Effect, package: &str, params: &Map<String, Value>, skip: &[&str]) -> Result<(), String> {
    for (name, value) in params {
        if skip.contains(&name.as_str()) {
            continue;
        }
        let result = match (param_numbers(value), value) {
            (Ok(Some(numbers)), _) => effect.params_mut().set(name, &numbers).map_err(|e| e.to_string()),
            (Ok(None), Value::String(text)) => effect.params_mut().set_str(name, text).map_err(|e| e.to_string()),
            (Ok(None), _) => Ok(()),
            (Err(message), _) => Err(message),
        };
        result.map_err(|e| format!("package {package}, parameter {name}: {e}"))?;
    }
    Ok(())
}

/// The parameters a clip's clock drives, in seconds. Only those of a package that declares them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ClockParams {
    time: bool,
    duration: bool,
}

/// Which clock parameters `package` declares.
fn clock_params(package: &Package) -> ClockParams {
    let declares = |wanted: &str| package.manifest.params.iter().any(|param| param.name == wanted);
    ClockParams { time: declares(CLIP_TIME), duration: declares(CLIP_DURATION) }
}

impl ClockParams {
    /// The clock parameter names this package declares, which are never taken from a project.
    fn driven(self) -> Vec<&'static str> {
        [(self.time, CLIP_TIME), (self.duration, CLIP_DURATION)].into_iter().filter_map(|(declared, name)| declared.then_some(name)).collect()
    }

    /// `params` without the driven ones, so a stored value is ignored as a stored `progress` is.
    /// Borrows when nothing has to go, the usual case: this runs for every effect of every frame.
    fn user_params<'a>(self, params: &'a Map<String, Value>) -> Cow<'a, Map<String, Value>> {
        let driven = self.driven();
        if !driven.iter().any(|name| params.contains_key(*name)) {
            return Cow::Borrowed(params);
        }
        Cow::Owned(params.iter().filter(|(name, _)| !driven.contains(&name.as_str())).map(|(name, value)| (name.clone(), value.clone())).collect())
    }
}

/// Timeline ticks as the seconds a shader is given.
fn seconds(time: Time) -> f64 {
    time.ticks() as f64 / TICKS_PER_SECOND as f64
}

/// Gives each effect of a built clip graph the clock of the clip it runs on.
fn set_clip_clock(graph: &mut EffectGraph, clocks: &[ClockParams], effects: &[ProjectEffect], clock: ClipClock) -> Result<(), String> {
    for (index, (declared, effect)) in clocks.iter().zip(effects).enumerate() {
        for (is_declared, name, value) in [(declared.time, CLIP_TIME, clock.elapsed), (declared.duration, CLIP_DURATION, clock.duration)] {
            if is_declared {
                graph.set_param(&format!("fx{index}.{name}"), &[seconds(value)]).map_err(|e| format!("package {}: setting {name} failed: {e}", effect.package))?;
            }
        }
    }
    Ok(())
}

/// What a built graph is tied to: the package, which parameters were set (one left out must go
/// back to its default) and every text value, since an expression needs new shaders. Numbers are
/// not part of it, so dragging a slider only updates the uniforms.
fn graph_shape(package: &str, params: &Map<String, Value>) -> String {
    let mut shape = package.to_owned();
    for (name, value) in params {
        shape.push('\0');
        shape.push_str(name);
        if let Value::String(text) = value {
            shape.push('=');
            shape.push_str(text);
        }
    }
    shape
}

/// The numbers of `wanted` that differ from what the graph was last given, as (name, numbers).
fn changed_numbers<'a>(applied: &Map<String, Value>, wanted: &'a Map<String, Value>) -> Vec<(&'a str, Result<Vec<f64>, String>)> {
    wanted
        .iter()
        .filter(|(name, value)| applied.get(name.as_str()) != Some(*value))
        .filter_map(|(name, value)| match param_numbers(value) {
            Ok(Some(numbers)) => Some((name.as_str(), Ok(numbers))),
            Ok(None) => None,
            Err(message) => Some((name.as_str(), Err(message))),
        })
        .collect()
}

/// Brings a built graph from `applied` to `wanted`. `prefix` selects the effect inside the graph.
fn update_graph_params(graph: &mut EffectGraph, prefix: &str, package: &str, applied: &Map<String, Value>, wanted: &Map<String, Value>) -> Result<(), String> {
    for (name, numbers) in changed_numbers(applied, wanted) {
        let set = numbers.and_then(|numbers| graph.set_param(&format!("{prefix}{name}"), &numbers).map_err(|e| e.to_string()));
        set.map_err(|e| format!("package {package}, parameter {name}: {e}"))?;
    }
    Ok(())
}

/// Whether a graph whose numbers were just updated can no longer run: gpufx fixes the sizes its
/// size functions compute, and refuses to go on when a parameter they read has changed. Costs no
/// GPU work when the sizes are already known, and tells before any fence is staged. For new input
/// sizes a shader computes them with a submit, hence the gate.
fn needs_rebuild(gpu: &Gpu, graph: &EffectGraph, pads: &[(u32, u32)]) -> bool {
    let _gate = gpu.lock_submits();
    graph.output_size(0, pads).is_err()
}

/// How many graph shapes a clip keeps: its own effects, and those with the effect of an enter or
/// an exit preset added, so crossing the edges of the windows again builds nothing.
const CLIP_GRAPH_SHAPES: usize = 3;

/// A built clip graph and the parameters it has now.
struct ClipGraph {
    graph: EffectGraph,
    applied: Vec<Map<String, Value>>,
    /// One per effect, in order.
    clocks: Vec<ClockParams>,
}

struct TransitionGraph {
    graph: EffectGraph,
    /// Whether the transition runs a second time on the mattes of both sides (see
    /// [`build_transition_graph`]): its parameters are then set on both runs.
    matted: bool,
    applied: Map<String, Value>,
    /// The frame count of the compositor when it was last run.
    last_used: u64,
}

/// Implements [`Compositor`] on a [`Gpu`]. Single threaded, one per [`Gpu`] (see the crate docs).
pub struct D3d12Compositor {
    gpu: Arc<Gpu>,
    paths: Arc<ProjectPaths>,
    width: u32,
    height: u32,
    images: ImageSlots<Image>,
    /// Images handed back through [`D3d12Compositor::recycle`], ready to be reused.
    spares: Vec<Image>,
    clip_graphs: ClipCache<[String], ClipGraph>,
    transition_graphs: HashMap<String, TransitionGraph>,
    /// The frame count each clip graph's key was last seen in, for dropping unused ones.
    clip_graphs_used: HashMap<ClipKey, u64>,
    /// Frames ended through [`Compositor::end_frame`].
    frames: u64,
    overlay: EffectGraph,
    /// The overlay that puts a clip at its place; its numbers change clip by clip.
    placer: EffectGraph,
    /// Draws a clip that is turned. Built the first time one is.
    rotator: Option<EffectGraph>,
    /// The corner pin placer, loaded on first use (see [`crate::pinned_place`]).
    pinner: Option<EffectGraph>,
    /// The corner pin placer of a picture of another size than the image it writes (a layer
    /// canvas larger than its parent's images), loaded on first use.
    sized_pinner: Option<EffectGraph>,
    /// Cuts a placed clip to its crop rectangle, loaded on first use (see [`crate::crop_rect`]).
    cropper: Option<EffectGraph>,
    /// The gaussian blur of a blurred clip, loaded the first time one is drawn.
    blurrer: Option<EffectGraph>,
    /// Set once the blur package failed to load, so clips draw unblurred and the warning shows once.
    blur_unavailable: bool,
    /// Mixes a hidden copy into a region, for censor clips and effect regions. Built the first time
    /// one is drawn.
    censor_mixer: Option<EffectGraph>,
    /// The points of the polygon censor regions drawn lately, each uploaded as a row of
    /// [`crate::censor_mix::POINTS_WIDTH`] pixels the censor mix reads, newest last.
    censor_points: Vec<(Vec<u8>, Image)>,
    /// The size of the output frame. `width` and `height` are the size of the images being made,
    /// larger for the canvas of a layer shown larger than the output ([`Compositor::set_image_size`]).
    output: (u32, u32),
    /// A fully transparent image of each size asked lately, only ever read, with the frame it was
    /// last asked in. Not in the pool, whose images hold old pictures. The one of the output size
    /// stays; one of another size (a layer canvas) goes back to the pool once unused for
    /// [`IMAGE_IDLE_FRAMES`] frames or when more than [`MAX_SIZED_TRANSPARENT`] others are kept.
    transparent: Vec<(ImageId, u64)>,
    /// The parameters measured in pixels of each package opened, scaled on a layer canvas larger
    /// than the output ([`Self::with_pixels_scaled`]).
    pixel_params: HashMap<String, Arc<[PixelParam]>>,
    stills: HashMap<StillKey, CachedStill>,
    stills_used: u64,
    /// How many times an image file was read and decoded.
    still_decodes: u64,
    /// The error of each image file that could not be decoded, by its absolute path, with the
    /// size and modification time it had: it is not decoded again until it changes.
    failed_stills: HashMap<PathBuf, ((u64, Option<SystemTime>), String)>,
    /// The decoded frames of each animated file a clip has open, by its absolute path, while the
    /// file stays the same; let go with the last clip that shows it.
    animations: HashMap<PathBuf, ((u64, Option<SystemTime>), Weak<AnimatedPicture>)>,
    /// Draws text clips. The shared system one unless set, taken the first time text is drawn.
    text_rasterizer: Option<Arc<Mutex<TextRasterizer>>>,
    /// The size each text has at scale 1 before any shrinking, by the digest of its JSON and the
    /// output height, so a text in the cache is found without shaping it again to learn the scale
    /// it needs.
    text_sizes: HashMap<([u8; 32], u32), (u32, u32)>,
    /// How many times text was rasterized.
    text_rasterizations: u64,
    /// The font families text asked for and did not find, so the default font drew it.
    missing_font_families: Vec<String>,
    readback: Option<wgpu::Buffer>,
    /// Passed to every decoder this compositor opens; see [`SequentialDecoder::set_abort`].
    abort: Option<(Arc<AtomicBool>, Duration)>,
    /// Passed to every decoder with the clock: closing cancels a decode at once.
    closing: Option<Arc<AtomicBool>>,
    /// Marked by [`D3d12Compositor::publish`]; a decode is cancelled by a newer request only while it is fresh.
    publish_clock: Arc<PublishClock>,
    /// Set while the preview plays; passed to every forward video decoder (see [`SequentialDecoder::set_fast_preview`]).
    fast_preview: Arc<AtomicBool>,
    /// The matting models, loaded the first time a clip asks; `None` when missing or broken.
    matte_models: HashMap<MatteModel, Option<gpufx_core::nn::FrameMatte>>,
    /// Why a matting model could not be used, once per model.
    matte_problems: Vec<String>,
    /// Raw mattes at the model size, for every source frame matted lately (see [`crate::matte`]).
    matte_cache: MatteCache<MatteKey, Arc<wgpu::Texture>>,
    matte_shaper: Option<MatteShaper>,
    /// The scale (and turn) that brings a matted clip's source to the project size, by clip.
    matte_leads: ClipCache<[String], EffectGraph>,
    /// A second decoder of a matted clip's file, for the frames of its temporal window.
    matte_neighbours: HashMap<ClipKey, (Arc<str>, SequentialDecoder)>,
    /// The timestamps of the temporal window of a frame (file, pts, length), once decoded.
    matte_windows: HashMap<(Arc<str>, i64, u32), Vec<i64>>,
}

/// How many temporal windows are remembered before the list starts over.
const MAX_MATTE_WINDOWS: usize = 8192;

/// Runs `matte` on `image` (the project size) and returns the raw matte at the model size.
fn run_matte(gpu: &Gpu, matte: &mut gpufx_core::nn::FrameMatte, image: &Image) -> Result<Arc<wgpu::Texture>, String> {
    image.wait()?;
    let (width, height) = (image.width, image.height);
    let (model_width, model_height) = matte.prepare(width, height).map_err(|e| format!("matting: {e}"))?;
    let raw = matte_texture(&gpu.device, model_width, model_height, true);
    let mut before = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("matte state") });
    image.record_transition(&mut before, wgpu::TextureUses::RESOURCE, false);
    let mut main = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("matte") });
    matte.encode(&mut main, &image.view, width, height).map_err(|e| format!("matting: {e}"))?;
    matte.draw(&mut main, &raw.create_view(&Default::default())).map_err(|e| format!("matting: {e}"))?;
    let mut after = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("matte state back") });
    image.record_transition(&mut after, wgpu::TextureUses::RESOURCE, true);
    {
        let _gate = gpu.lock_submits();
        gpu.queue.submit([before.finish(), main.finish(), after.finish()]);
    }
    gpu.check_errors()?;
    Ok(Arc::new(raw))
}

/// The bytes of a raw matte texture.
fn texture_bytes(texture: &wgpu::Texture) -> u64 {
    u64::from(texture.width()) * u64::from(texture.height()) * 4
}

impl D3d12Compositor {
    /// A decoder for a clip of `source` that plays backwards, with the same abort policy as the
    /// forward one of `open_decoder`.
    fn open_reverse_decoder(&self, source: &str) -> Result<ReverseDecoder, RenderError> {
        let mut decoder = ReverseDecoder::open(&self.paths.source_path(source), self.gpu.raw_device()).map_err(RenderError)?;
        decoder.set_wait_queue(self.gpu.raw_queue().map_err(RenderError)?);
        if let Some((flag, grace)) = &self.abort {
            decoder.set_abort(flag.clone(), *grace);
            decoder.set_abort_policy(self.closing.clone(), Some(self.publish_clock.clone()));
        } else {
            decoder.set_abort_policy(self.closing.clone(), None);
        }
        Ok(decoder)
    }

    /// A compositor writing images of `width` x `height`.
    pub fn new(gpu: Arc<Gpu>, paths: Arc<ProjectPaths>, width: u32, height: u32) -> Result<Self, String> {
        engine::layer_render::set_text_measure(measure_text_box);
        let overlay = load_overlay(&gpu.context, &paths)?;
        let placer = load_overlay(&gpu.context, &paths)?;
        Ok(Self { gpu, paths, width, height, output: (width, height), images: ImageSlots::default(), spares: Vec::new(), clip_graphs: ClipCache::with_per_key(CLIP_GRAPH_SHAPES), transition_graphs: HashMap::new(), clip_graphs_used: HashMap::new(), frames: 0, overlay, placer, rotator: None, pinner: None, sized_pinner: None, cropper:
 None, blurrer: None, blur_unavailable: false, censor_mixer: None, censor_points: Vec::new(), transparent: Vec::new(), pixel_params: HashMap::new(), stills: HashMap::new(), stills_used: 0, still_decodes: 0, failed_stills: HashMap::new(), animations: HashMap::new(), text_rasterizer: None, text_sizes: HashMap::new(), text_rasterizations: 0, missing_font_families: Vec::new(), readback: None, abort: None, closing: None, publish_clock: Arc::default(), fast_preview: Arc::default(), matte_models: HashMap::new(), matte_problems: Vec::new(), matte_cache: MatteCache::new(MATTE_CACHE_BYTES), matte_shaper: None, matte_leads: ClipCache::with_per_key(2), matte_neighbours: HashMap::new(), matte_windows: HashMap::new() })
    }

    /// Why matting models could not be used, once per model: missing or failing to load. A clip
    /// whose model is not available is drawn without its matte.
    pub fn matte_problems(&self) -> &[String] {
        &self.matte_problems
    }

    /// How many raw mattes the cache holds, and their bytes. For tests and diagnostics.
    pub fn matte_cache_usage(&self) -> (usize, u64) {
        (self.matte_cache.len(), self.matte_cache.bytes())
    }

    /// Sets the memory budget of the raw matte cache, emptying it.
    pub fn set_matte_cache_budget(&mut self, bytes: u64) {
        self.matte_cache = MatteCache::new(bytes);
    }

    /// Loads the model of `model` once; whether it is available.
    fn ensure_matte_model(&mut self, model: MatteModel) -> bool {
        if !self.matte_models.contains_key(&model) {
            let loaded = match find_matting_model(model, self.paths.package_roots()) {
                None => Err(format!("the matting model {} is not installed", model.package_id().unwrap_or("?"))),
                Some(path) => gpufx_core::nn::FrameMatte::open(self.gpu.context.clone(), &path, gpufx_core::nn::Precision::Auto).map_err(|e| format!("the matting model {} failed to load: {e}", path.display())),
            };
            let loaded = match loaded {
                Ok(matte) => Some(matte),
                Err(message) => {
                    self.matte_problems.push(message);
                    None
                }
            };
            self.matte_models.insert(model, loaded);
        }
        matches!(self.matte_models.get(&model), Some(Some(_)))
    }

    /// Runs the lead graph of clip `key` (scale, turn) on `input` into a new image.
    fn run_matte_lead(&mut self, key: ClipKey, input: &mut D3d12Frame, turns: u8, still: bool, info: &FrameInfo) -> Result<ImageId, String> {
        let image = self.acquire()?;
        let (gpu, paths, width, height) = (&self.gpu, &self.paths, self.width, self.height);
        let size = if (width, height) == self.output { String::new() } else { format!("\0size{width}x{height}") };
        let shape = [format!("\0lead{turns}"), if still { "\0still".to_owned() } else { String::new() }, size];
        let result = self
            .matte_leads
            .get_or_build(key, shape.as_slice(), || build_clip_graph(&gpu.context, paths, width, height, &[], false, turns).map(|(graph, _)| graph))
            .and_then(|graph| Self::run_graph(gpu, graph, std::slice::from_mut(input), &mut self.images, image, info));
        match result {
            Ok(()) => Ok(image),
            Err(message) => {
                self.release_image(image);
                Err(message)
            }
        }
    }

    /// The raw matte of the picture in `image`, from the cache when `key` names it.
    fn raw_matte(&mut self, model: MatteModel, key: Option<MatteKey>, image: ImageId) -> Result<Arc<wgpu::Texture>, String> {
        if let Some(found) = key.as_ref().and_then(|key| self.matte_cache.get(key)) {
            return Ok(found);
        }
        let matte = self.matte_models.get_mut(&model).and_then(Option::as_mut).ok_or("the matting model is not loaded")?;
        let raw = run_matte(&self.gpu, matte, &self.images[image.0])?;
        if let Some(key) = key {
            self.matte_cache.insert(key, raw.clone(), texture_bytes(&raw));
        }
        Ok(raw)
    }

    /// A decoder of `origin` for the temporal window of clip `key`, with the abort policy of the
    /// clip's own decoder.
    fn open_neighbour_decoder(&self, origin: &str) -> Result<SequentialDecoder, String> {
        let mut decoder = SequentialDecoder::open(Path::new(origin), self.gpu.raw_device())?;
        if let Some((flag, grace)) = &self.abort {
            decoder.set_abort(flag.clone(), *grace);
            decoder.set_abort_policy(self.closing.clone(), Some(self.publish_clock.clone()));
        } else {
            decoder.set_abort_policy(self.closing.clone(), None);
        }
        Ok(decoder)
    }

    /// The raw mattes of the `temporal` source frames before `pts` in `origin`, oldest first: from
    /// the cache when the window is known and every frame of it is there, else decoded oldest
    /// first by the clip's second decoder, the frames already cached not run again. A frame whose
    /// matte fails is left out; a failed decode leaves the whole window out (a cancel stops it).
    fn neighbour_mattes(&mut self, key: ClipKey, origin: &Arc<str>, pts: i64, temporal: u32, key_of: &dyn Fn(i64) -> MatteKey, model: MatteModel, info: &FrameInfo) -> Result<Vec<Arc<wgpu::Texture>>, String> {
        let window_key = (origin.clone(), pts, temporal);
        if let Some(window) = self.matte_windows.get(&window_key).cloned() {
            let found: Option<Vec<_>> = window.iter().map(|neighbour| self.matte_cache.get(&key_of(*neighbour))).collect();
            if let Some(found) = found {
                return Ok(found);
            }
        }
        let mut decoder = match self.matte_neighbours.remove(&key) {
            Some((open, decoder)) if open == *origin => decoder,
            _ => self.open_neighbour_decoder(origin)?,
        };
        let mut mattes: HashMap<i64, Arc<wgpu::Texture>> = HashMap::new();
        let turns = key_of(pts).turns;
        let walked = decoder.frames_before(pts, temporal as usize, |frame| {
            let matte_key = key_of(frame.pts);
            if let Some(found) = self.matte_cache.get(&matte_key) {
                mattes.insert(frame.pts, found);
                return Ok(());
            }
            let mut input = decoded_input(frame)?;
            let image = self.run_matte_lead(key, &mut input, turns, false, info)?;
            frame.raise_fence_value(input.fence_value);
            let raw = self.raw_matte(model, Some(matte_key), image);
            self.release_image(image);
            match raw {
                Ok(raw) => {
                    mattes.insert(frame.pts, raw);
                }
                Err(message) if crate::decoder::is_cancelled(&message) => return Err(message),
                Err(_) => {}
            }
            Ok(())
        });
        self.matte_neighbours.insert(key, (origin.clone(), decoder));
        let window = match walked {
            Ok(window) => window,
            Err(message) if crate::decoder::is_cancelled(&message) => return Err(message),
            Err(_) => Vec::new(),
        };
        if self.matte_windows.len() >= MAX_MATTE_WINDOWS {
            self.matte_windows.clear();
        }
        self.matte_windows.insert(window_key, window.clone());
        Ok(window.iter().filter_map(|neighbour| mattes.get(neighbour).cloned()).collect())
    }

    /// The picture of `frame` at the project size with its alpha cut out by `matte`, in a new
    /// image; `None` when the model is not available (the clip is then drawn without it).
    fn matted_picture(&mut self, key: ClipKey, frame: &mut SourceFrame, matte: &ClipMatte, info: &FrameInfo) -> Result<Option<ImageId>, String> {
        if !self.ensure_matte_model(matte.model) {
            return Ok(None);
        }
        let turns = frame.turns();
        let mut input = frame.input()?;
        let picture = self.run_matte_lead(key, &mut input, turns, frame.is_still(), info)?;
        frame.raise_fence_value(input.fence_value);
        let result = self.cut_out(key, frame, matte, turns, picture, info);
        self.release_image(picture);
        result.map(Some)
    }

    fn cut_out(&mut self, key: ClipKey, frame: &SourceFrame, matte: &ClipMatte, turns: u8, picture: ImageId, info: &FrameInfo) -> Result<ImageId, String> {
        let (width, height) = (self.width, self.height);
        let (identity, video) = match frame {
            SourceFrame::Video(decoded) => (decoded.origin.clone().map(|origin| (origin, decoded.pts)), true),
            SourceFrame::Still(still) => (still.origin.clone().map(|origin| (origin, 0)), false),
            _ => (None, false),
        };
        let model = matte.model;
        let mut raws = Vec::new();
        if let Some((origin, pts)) = identity.as_ref().filter(|_| video && matte.temporal > 0) {
            let key_of = |pts: i64| MatteKey { origin: origin.clone(), pts, model, width, height, turns };
            raws = self.neighbour_mattes(key, origin, *pts, matte.temporal.min(engine::MAX_MATTE_TEMPORAL), &key_of, model, info)?;
        }
        let current = identity.as_ref().map(|(origin, pts)| MatteKey { origin: origin.clone(), pts: *pts, model, width, height, turns });
        raws.push(self.raw_matte(model, current, picture)?);
        let out = self.acquire()?;
        if let Err(message) = self.shape_into(&raws, matte, picture, out) {
            self.release_image(out);
            return Err(message);
        }
        Ok(out)
    }

    /// Writes the picture of `picture` with the alpha `raws` and `matte` give into `out`.
    fn shape_into(&mut self, raws: &[Arc<wgpu::Texture>], matte: &ClipMatte, picture: ImageId, out: ImageId) -> Result<(), String> {
        let gpu = self.gpu.clone();
        let (width, height) = (self.width, self.height);
        let shaper = self.matte_shaper.get_or_insert_with(|| MatteShaper::new(&gpu.device));
        let (source, target) = (&self.images[picture.0], &self.images[out.0]);
        source.wait()?;
        target.wait()?;
        let storage = import_texture(&gpu, &target.resource, extent(width, height), wgpu::TextureUsages::STORAGE_BINDING, wgpu::TextureUses::STORAGE_READ_WRITE);
        let storage_view = storage.create_view(&Default::default());
        let views: Vec<wgpu::TextureView> = raws.iter().map(|raw| raw.create_view(&Default::default())).collect();
        let mut before = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("matte apply state") });
        source.record_transition(&mut before, wgpu::TextureUses::RESOURCE, false);
        target.record_transition(&mut before, wgpu::TextureUses::STORAGE_READ_WRITE, false);
        let mut main = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("matte apply") });
        shaper.encode(&gpu.device, &mut main, &views, matte, &source.view, &storage_view, width, height);
        let mut after = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("matte apply state back") });
        source.record_transition(&mut after, wgpu::TextureUses::RESOURCE, true);
        target.record_transition(&mut after, wgpu::TextureUses::STORAGE_READ_WRITE, true);
        {
            let _gate = gpu.lock_submits();
            gpu.queue.submit([before.finish(), main.finish(), after.finish()]);
        }
        gpu.check_errors()?;
        self.images[out.0].premultiplied = false;
        Ok(())
    }

    /// Makes `closing` stop the decoders opened from now on at once, and lets a newer request stop
    /// them only while a frame was published lately. Call after [`Self::set_abort`].
    pub fn set_closing(&mut self, closing: Arc<AtomicBool>) {
        self.closing = Some(closing);
    }

    /// Tells the video decoders whether the preview plays, which lets those of fast clips decode
    /// keyframes only; see [`SequentialDecoder::set_fast_preview`]. Never set for export.
    pub fn set_fast_preview(&self, playing: bool) {
        self.fast_preview.store(playing, Ordering::Relaxed);
    }

    /// Lets `flag` stop the decoders opened from now on; see [`SequentialDecoder::set_abort`].
    pub fn set_abort(&mut self, flag: Arc<AtomicBool>, grace: Duration) {
        self.abort = Some((flag, grace));
    }

    /// Runs `work` with no abort flag, so what it decodes is not stopped by a newer preview request.
    /// The closing flag still stops it.
    pub fn without_abort<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R {
        let saved = self.abort.take();
        let result = work(self);
        self.abort = saved;
        result
    }

    fn acquire(&mut self) -> Result<ImageId, String> {
        let (gpu, width, height) = (&self.gpu, self.width, self.height);
        self.images.acquire_fitting(|image| (image.width, image.height) == (width, height), || Image::create(gpu, width, height)).map(ImageId)
    }

    /// How many pool images exist, in use or idle. For tests and diagnostics.
    pub fn pool_images(&self) -> usize {
        self.images.live()
    }

    /// How many clip and transition graphs are kept. For tests and diagnostics.
    pub fn cached_graphs(&self) -> (usize, usize) {
        (self.clip_graphs.len(), self.transition_graphs.len())
    }

    fn info(at: FrameContext) -> FrameInfo {
        // Seconds for shaders only; the timeline itself stays in integer ticks.
        FrameInfo::new(at.time.ticks() as f64 / engine::TICKS_PER_SECOND as f64, at.index as u64)
    }

    /// Waits for `image` and takes it out of the pool for use outside the compositor, leaving
    /// another image in its slot. `None` for the blank image. The caller still releases `image`.
    pub fn publish(&mut self, image: ImageId) -> Result<Option<SharedImage>, String> {
        if image == BLANK_IMAGE {
            return Ok(None);
        }
        self.images[image.0].wait()?;
        self.publish_clock.mark();
        let replacement = match self.spares.pop() {
            Some(spare) => spare,
            None => Image::create(&self.gpu, self.output.0, self.output.1)?,
        };
        Ok(Some(SharedImage { image: std::mem::replace(&mut self.images[image.0], replacement) }))
    }

    /// Takes back a published image for reuse. Every GPU use of it must have finished.
    pub fn recycle(&mut self, shared: SharedImage) {
        if (shared.image.width, shared.image.height) == self.output && self.spares.len() < MAX_SPARE_IMAGES {
            self.spares.push(shared.image);
        }
    }

    /// Runs `graph` into the image `output` and records the fence value it will reach.
    fn run_graph(gpu: &Gpu, graph: &mut EffectGraph, inputs: &mut [D3d12Frame], images: &mut (impl std::ops::IndexMut<usize, Output = Image> + ?Sized), output: ImageId, info: &FrameInfo) -> Result<(), String> {
        let mut outputs = [images[output.0].frame()];
        let pads: Vec<(u32, u32)> = inputs.iter().map(|frame| (frame.width, frame.height)).collect();
        // A shader that computes an output size submits once for new input sizes, so it happens
        // here, under the gate; the call below then finds the answer. A failure ends the step here:
        // the answer is not kept, so the call below would compute it again outside the gate.
        {
            let _gate = gpu.lock_submits();
            let size = graph.output_size(0, &pads).map_err(|e| format!("computing the output size failed: {e}"))?;
            // A graph writes at the size of the image it is given: a canvas of another size than
            // the images being made goes through a graph that says so (the sized pinner).
            debug_assert_eq!(size, (outputs[0].width, outputs[0].height), "a graph writes {size:?} into an image of {} x {}", outputs[0].width, outputs[0].height);
        }
        // SAFETY: the resources and fences are live objects of the shared device, in COMMON once
        // their fences reach the values passed, and not reused by others before the fences signal.
        // A submit from another thread must not consume the fences this call stages: the submit
        // gate is held for that part only, so building pipelines does not stop the UI.
        unsafe { graph.process_d3d12_with_submit_lock(inputs, &mut outputs, Some(info), || gpu.lock_submits()) }.map_err(|e| format!("process_d3d12 failed: {e}"))?;
        images[output.0].fence_value = outputs[0].fence_value;
        images[output.0].premultiplied = false;
        Ok(())
    }

    /// The decoder of an image file: an animated WebP plays its frames, any other picture is a still.
    fn open_image(&mut self, path: &Path) -> Result<SourceDecoder, String> {
        let metadata = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let stamp = (metadata.len(), metadata.modified().ok());
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if self.stills.get(&StillKey::File(absolute.clone())).is_some_and(|cached| cached.stamp == stamp) {
            return self.load_still(path).map(SourceDecoder::Still);
        }
        let shared = self.animations.get(&absolute).filter(|(seen, _)| *seen == stamp).and_then(|(_, picture)| picture.upgrade());
        if shared.is_none() {
            if let Some((seen, message)) = self.failed_stills.get(&absolute) {
                if *seen == stamp {
                    return Err(message.clone());
                }
            }
            self.check_still_abort()?;
        }
        let picture = match shared {
            Some(picture) => picture,
            None => match {
                self.still_decodes += 1;
                let decoded = read_animation(path);
                self.remember_still_failure(&absolute, stamp, decoded)?
            } {
                Some(picture) => {
                    let picture = Arc::new(picture);
                    self.animations.retain(|_, (_, picture)| picture.strong_count() > 0);
                    self.animations.insert(absolute.clone(), (stamp, Arc::downgrade(&picture)));
                    picture
                }
                None => return self.load_still(path).map(SourceDecoder::Still),
            },
        };
        let origin = Arc::from(format!("{}|{}|{:?}", absolute.display(), stamp.0, stamp.1));
        Ok(SourceDecoder::Animated(Arc::new(AnimatedStill { picture, origin, shown: Mutex::new(None) })))
    }

    /// The still of `path`, decoded once and kept on the GPU while the file stays the same.
    fn load_still(&mut self, path: &Path) -> Result<Arc<StillImage>, String> {
        let metadata = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let stamp = (metadata.len(), metadata.modified().ok());
        self.stills_used += 1;
        let key = StillKey::File(std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        if let Some(cached) = self.stills.get_mut(&key) {
            if cached.stamp == stamp {
                cached.last_used = self.stills_used;
                return Ok(cached.still.clone());
            }
        }
        self.check_still_abort()?;
        self.still_decodes += 1;
        let StillKey::File(absolute) = &key else { unreachable!("a file key") };
        let absolute = absolute.clone();
        let decoded = read_still(path);
        let picture = self.remember_still_failure(&absolute, stamp, decoded)?;
        self.insert_still(key, stamp, picture)
    }

    /// `decoded`, remembering its error for the file at `absolute` as it is (`stamp`), so a broken
    /// file is not read and decoded again on every frame; a success forgets an earlier error. Only
    /// an error of the content is remembered: when the file cannot be opened and read now (held by
    /// another program, a drive that went away), the error may pass, so it is tried again.
    fn remember_still_failure<T>(&mut self, absolute: &Path, stamp: (u64, Option<SystemTime>), decoded: Result<T, String>) -> Result<T, String> {
        match &decoded {
            Ok(_) => {
                self.failed_stills.remove(absolute);
            }
            Err(message) if readable(absolute) => {
                self.failed_stills.insert(absolute.to_path_buf(), (stamp, message.clone()));
            }
            Err(_) => {
                self.failed_stills.remove(absolute);
            }
        }
        decoded
    }

    /// Stops before an image file is decoded while the compositor is closing, or while a newer
    /// preview request waits and a frame was shown lately (the rule of
    /// [`SequentialDecoder::set_abort`], with no grace: a still is decoded in one go).
    fn check_still_abort(&self) -> Result<(), String> {
        let closing = self.closing.as_ref().is_some_and(|closing| closing.load(Ordering::Relaxed));
        let newer_waits = self.abort.as_ref().is_some_and(|(flag, _)| flag.load(Ordering::Relaxed));
        if crate::decoder::should_abort(newer_waits, closing, Duration::ZERO, Duration::ZERO, self.publish_clock.is_fresh()) {
            return Err(crate::decoder::cancelled_error());
        }
        Ok(())
    }

    /// Draws text clips with `rasterizer` instead of the shared one with the system fonts.
    pub fn set_text_rasterizer(&mut self, rasterizer: Arc<Mutex<TextRasterizer>>) {
        self.text_rasterizer = Some(rasterizer);
    }

    /// How many times this compositor has read and decoded an image file.
    pub fn still_decodes(&self) -> u64 {
        self.still_decodes
    }

    /// How many times this compositor has rasterized text.
    pub fn text_rasterizations(&self) -> u64 {
        self.text_rasterizations
    }

    /// The font families text clips asked for that are not installed, so the default font drew
    /// them; for a warning.
    pub fn missing_font_families(&self) -> &[String] {
        &self.missing_font_families
    }

    /// The size `text` has at scale 1, before shrinking to the rasterizer's limits.
    fn measure(&mut self, text: &TextContent) -> (u32, u32) {
        let rasterizer = self.text_rasterizer.get_or_insert_with(gpufx_text::shared).clone();
        let size = rasterizer.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).measure(text, self.output.1, 1.0);
        size
    }

    fn rasterize(&mut self, text: &TextContent, scale: f32, styles: &[engine::WordStyle], poses: &[UnitPoses]) -> gpufx_text::TextImage {
        let rasterizer = self.text_rasterizer.get_or_insert_with(gpufx_text::shared).clone();
        // A panic in another user leaves the fonts as they were, so the lock is still fine to take.
        let mut rasterizer = rasterizer.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let image = if poses.is_empty() { rasterizer.rasterize_words(text, self.output.1, scale, styles) } else { rasterizer.rasterize_units(text, self.output.1, scale, poses) };
        drop(rasterizer);
        self.text_rasterized(&image);
        image
    }

    /// Counts a text drawn and warns once about a font family it did not find.
    fn text_rasterized(&mut self, image: &gpufx_text::TextImage) {
        self.text_rasterizations += 1;
        if let Some(family) = &image.missing_family {
            if !self.missing_font_families.contains(family) {
                eprintln!("text: font family '{family}' is not installed; the default font draws it");
                self.missing_font_families.push(family.clone());
            }
        }
    }

    /// The still of a text clip, rasterized sharp enough for the widest the clip is shown (see
    /// [`engine::text_raster_scale`], which rounds to steps) and kept like an
    /// image, by its text, output height and scale. Only measured, not drawn, to learn the scale.
    /// `styles` are the looks of its words at one karaoke step (see
    /// [`gpufx_text::TextRasterizer::rasterize_words`]), part of the key too, and so are `poses`,
    /// the poses of its units on one frame of a text whose characters move (see
    /// [`gpufx_text::TextRasterizer::rasterize_units`]).
    fn load_text(&mut self, clip: &Clip, text: &TextContent, styles: &[engine::WordStyle], poses: &[UnitPoses]) -> Result<Arc<StillImage>, String> {
        let text = self.resolved_text(text);
        let text = &*text;
        let (digest, scale) = self.text_digest_and_scale(clip, text)?;
        let digest = if styles.is_empty() { digest } else { Sha256::new().chain_update(digest).chain_update(format!("{styles:?}").as_bytes()).finalize().into() };
        let digest = if poses.is_empty() { digest } else { Sha256::new().chain_update(digest).chain_update(poses_key(poses).as_bytes()).finalize().into() };
        let key = StillKey::Text { digest, output_height: self.output.1, scale: scale.to_bits() };
        self.stills_used += 1;
        if let Some(cached) = self.stills.get_mut(&key) {
            cached.last_used = self.stills_used;
            return Ok(cached.still.clone());
        }
        let image = self.rasterize(text, scale, styles, poses);
        let picture = premultiplied_still(image.width, image.height, image.pixels);
        self.insert_still(key, (0, None), picture)
    }

    /// `text` with a font file named relative to the project read from the project folder, and a
    /// font of an installed font pack as the file it is. A font pack that cannot be resolved stays
    /// as it is, so the rasterizer draws with the default font and names it as missing. Texture
    /// pictures are resolved the same way, from text style packs; one that cannot be resolved stays,
    /// so its layer is left out and named.
    fn resolved_text<'a>(&self, text: &'a TextContent) -> std::borrow::Cow<'a, TextContent> {
        let file = |path: PathBuf| path.to_string_lossy().into_owned();
        let font = match &text.font {
            engine::FontRef::File { path } if Path::new(path).is_relative() => Some(file(self.paths.source_path(path))),
            engine::FontRef::Pack { pack, file: name } => self.paths.font_pack_path(pack, name).ok().map(file),
            _ => None,
        };
        let texture = |image: &engine::TextImageRef| match image {
            engine::TextImageRef::File { path } if Path::new(path).is_relative() => Some(file(self.paths.source_path(path))),
            engine::TextImageRef::Pack { pack, file: name, pack_type } => self.paths.texture_pack_path(pack_type.name(), pack, name).ok().map(file),
            _ => None,
        };
        let resolves_texture = gpufx_text::text_images(text).into_iter().any(|image| texture(image).is_some());
        if font.is_none() && !resolves_texture {
            return std::borrow::Cow::Borrowed(text);
        }
        let mut resolved = text.clone();
        if let Some(path) = font {
            resolved.font = engine::FontRef::File { path };
        }
        for paint in resolved.paints_mut() {
            if let engine::TextPaint::Texture(picture) = paint {
                if let Some(path) = texture(&picture.image) {
                    picture.image = engine::TextImageRef::File { path };
                }
            }
        }
        std::borrow::Cow::Owned(resolved)
    }

    /// The digest of `text` (resolved) and its font file, and the scale it is rasterized at for
    /// `clip` (see [`Self::load_text`]).
    fn text_digest_and_scale(&mut self, clip: &Clip, text: &TextContent) -> Result<([u8; 32], f32), String> {
        let json = serde_json::to_string(text).map_err(|e| format!("text: {e}"))?;
        // The stamps of the font file and the texture files are part of the key, so a changed file
        // is drawn again.
        let stamp = format!("{:?} {:?}", gpufx_text::text_font_stamp(text), gpufx_text::text_texture_stamps(text));
        let digest: [u8; 32] = Sha256::new().chain_update(json.as_bytes()).chain_update(stamp.as_bytes()).finalize().into();
        let size_key = (digest, self.output.1);
        let (width, height) = match self.text_sizes.get(&size_key) {
            Some(size) => *size,
            None => {
                let size = self.measure(text);
                if self.text_sizes.len() >= MAX_TEXT_SIZES {
                    self.text_sizes.clear();
                }
                self.text_sizes.insert(size_key, size);
                size
            }
        };
        let source_aspect = if width == 0 || height == 0 { 1.0 } else { f64::from(width) / f64::from(height) };
        let output_aspect = f64::from(self.output.0) / f64::from(self.output.1.max(1));
        let scale = text_raster_scale(clip.widest(output_aspect, source_aspect), self.output.0, width);
        Ok((digest, scale))
    }

    /// A frame of `moving` with its units at `poses`: the last one drawn when the poses are the
    /// same, else drawn now and kept in `moving` only (see [`MovingText`]). The rasterizer is held
    /// only to find or make the text's plan, not while the frame is drawn.
    fn draw_moving(&mut self, moving: &MovingText, poses: &[UnitPoses]) -> Result<Arc<StillImage>, String> {
        let text = moving.clip.text.as_ref().ok_or("a moving text of a clip without text")?;
        let text = self.resolved_text(text);
        let (_, scale) = self.text_digest_and_scale(&moving.clip, &text)?;
        let key = format!("{} {}", scale.to_bits(), poses_key(poses));
        if let Some((known, still)) = moving.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
            if *known == key {
                return Ok(still.clone());
            }
        }
        let rasterizer = self.text_rasterizer.get_or_insert_with(gpufx_text::shared).clone();
        let plan = rasterizer.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).prepare_units(&text, self.output.1, scale);
        let image = plan.draw(poses);
        let still = self.moving_still(image)?;
        *moving.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((key, still.clone()));
        Ok(still)
    }

    /// Draws a karaoke step in `scale` mode with its words at `scales`, or gives the picture last
    /// drawn for the same step and scales (see [`KaraokeSteps`]).
    fn draw_scaled(&mut self, steps: &KaraokeSteps, step: usize, styles: &[engine::WordStyle], scales: &[f32]) -> Result<Arc<StillImage>, String> {
        let text = steps.clip.text.as_ref().ok_or("a karaoke step of a clip without text")?;
        let text = self.resolved_text(text);
        let (_, scale) = self.text_digest_and_scale(&steps.clip, &text)?;
        let poses: Vec<engine::AnimationPose> = scales.iter().map(|scale| engine::AnimationPose { scale: f64::from(*scale), ..engine::AnimationPose::IDENTITY }).collect();
        let poses = [(engine::TextUnit::Word, poses)];
        let key = format!("{} {step} {}", scale.to_bits(), poses_key(&poses));
        if let Some((known, still)) = steps.scaled.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
            if *known == key {
                return Ok(still.clone());
            }
        }
        let rasterizer = self.text_rasterizer.get_or_insert_with(gpufx_text::shared).clone();
        let plan = rasterizer.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).prepare_units(&text, self.output.1, scale);
        let image = plan.draw_styled(&poses, styles);
        let still = self.moving_still(image)?;
        *steps.scaled.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((key, still.clone()));
        Ok(still)
    }

    /// Uploads a frame of a text whose units move, with the room of its margin.
    fn moving_still(&mut self, image: gpufx_text::TextImage) -> Result<Arc<StillImage>, String> {
        self.text_rasterized(&image);
        let (margin_x, margin_y) = image.margin;
        let inner = (image.width.saturating_sub(2 * margin_x), image.height.saturating_sub(2 * margin_y));
        let margin = if inner.0 == 0 || inner.1 == 0 { (0.0, 0.0) } else { (f64::from(margin_x) / f64::from(inner.0), f64::from(margin_y) / f64::from(inner.1)) };
        let picture = premultiplied_still(image.width, image.height, image.pixels);
        let aspect = if margin == (0.0, 0.0) { picture.aspect() } else { f64::from(inner.0) / f64::from(inner.1) };
        let uploaded = Image::upload(&self.gpu, &picture)?;
        Ok(Arc::new(StillImage { origin: None, aspect, has_alpha: picture.has_alpha, fence_value: AtomicU64::new(uploaded.fence_value), image: uploaded, margin }))
    }

    /// Draws a karaoke step that `frame` holds, or takes it from the still cache, and makes the
    /// frame that picture. Any other frame stays as it is.
    /// A text whose characters move is drawn with the poses of its units at `clock`, outside the
    /// still cache (see [`MovingText`]); once they rest it is the still text, from the cache.
    fn resolve_frame(&mut self, frame: &mut SourceFrame, clock: ClipClock) -> Result<(), String> {
        if let SourceFrame::Animated { animation, index } = frame {
            let (animation, index) = (animation.clone(), *index);
            let picture = &animation.picture.frames[index];
            let image = Image::upload(&self.gpu, picture)?;
            // Each frame names its own picture in the matte cache.
            let origin = Some(Arc::from(format!("{}#{index}", animation.origin)));
            let still = Arc::new(StillImage { origin, aspect: picture.aspect(), has_alpha: picture.has_alpha, fence_value: AtomicU64::new(image.fence_value), image, margin: (0.0, 0.0) });
            *animation.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((index, still.clone()));
            *frame = SourceFrame::Still(still);
            return Ok(());
        }
        if let SourceFrame::Units(moving) = frame {
            let moving = moving.clone();
            let text = moving.clip.text.as_ref().ok_or("a moving text of a clip without text")?;
            let shaped = text.shaped_content();
            let poses = engine::animation_unit_poses(&moving.clip.animation, clock, |unit| engine::unit_ranges(&shaped, unit).len());
            let rest = poses.iter().all(|(_, poses)| poses.iter().all(|pose| *pose == engine::AnimationPose { blur: pose.blur, ..engine::AnimationPose::IDENTITY }));
            let still = if rest { self.load_text(&moving.clip, text, &[], &[])? } else { self.draw_moving(&moving, &poses)? };
            *frame = SourceFrame::Still(still);
            return Ok(());
        }
        let SourceFrame::Step { steps, step, time } = frame else { return Ok(()) };
        let (steps, step, time) = (steps.clone(), *step, *time);
        let text = steps.clip.text.as_ref().ok_or("a karaoke step of a clip without text")?;
        let styles = engine::karaoke::word_styles(text, &steps.words, &engine::karaoke::step_states(&steps.words, &steps.times, step));
        let scales = engine::karaoke::word_scales(text, &steps.words, time);
        if scales.iter().any(|scale| *scale != 1.0) {
            *frame = SourceFrame::Still(self.draw_scaled(&steps, step, &styles, &scales)?);
            return Ok(());
        }
        // Every word is at its size: the scaled picture is not needed any more.
        *steps.scaled.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let still = self.load_text(&steps.clip, text, &styles, &[])?;
        *steps.shown.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((step, Arc::downgrade(&still)));
        *frame = SourceFrame::Still(still);
        Ok(())
    }

    fn insert_still(&mut self, key: StillKey, stamp: (u64, Option<SystemTime>), picture: StillPicture) -> Result<Arc<StillImage>, String> {
        let image = Image::upload(&self.gpu, &picture)?;
        let bytes = u64::from(picture.width) * u64::from(picture.height) * 4;
        let origin = match &key {
            StillKey::File(path) => Some(Arc::from(format!("{}|{}|{:?}", path.display(), stamp.0, stamp.1))),
            StillKey::Text { .. } => None,
        };
        let still = Arc::new(StillImage { origin, aspect: picture.aspect(), has_alpha: picture.has_alpha, fence_value: AtomicU64::new(image.fence_value), image, margin: (0.0, 0.0) });
        self.stills.insert(key, CachedStill { stamp, still: still.clone(), bytes, last_used: self.stills_used });
        self.trim_stills();
        Ok(still)
    }

    /// Lets go of the stills used longest ago, while over the limit. One on a clip stays.
    fn trim_stills(&mut self) {
        let mut total: u64 = self.stills.values().map(|cached| cached.bytes).sum();
        while total > STILL_CACHE_BYTES {
            let oldest = self.stills.iter().filter(|(_, cached)| Arc::strong_count(&cached.still) == 1).min_by_key(|(_, cached)| cached.last_used).map(|(key, cached)| (key.clone(), cached.bytes));
            let Some((key, bytes)) = oldest else { break };
            self.stills.remove(&key);
            total -= bytes;
        }
    }

    /// The transparent image of the size being made. A new committed resource is zeroed, and
    /// nothing ever writes to it while it is one.
    fn transparent_image(&mut self) -> Result<ImageId, String> {
        let size = (self.width, self.height);
        let frame = self.frames;
        let images = &self.images;
        if let Some((image, used)) = self.transparent.iter_mut().find(|(image, _)| (images[image.0].width, images[image.0].height) == size) {
            *used = frame;
            return Ok(*image);
        }
        let image = ImageId(self.images.push(Image::create(&self.gpu, size.0, size.1)?));
        self.transparent.push((image, frame));
        self.forget_transparent(|_| false);
        Ok(image)
    }

    /// Gives the transparent images of other sizes than the output back to the pool (where they
    /// are written and dropped as any other) when `old` says so of the frame they were last asked
    /// in, and the least lately asked past [`MAX_SIZED_TRANSPARENT`].
    fn forget_transparent(&mut self, old: impl Fn(u64) -> bool) {
        let output = self.output;
        let images = &self.images;
        let (mut sized, kept): (Vec<_>, Vec<_>) = self.transparent.drain(..).partition(|(image, _)| (images[image.0].width, images[image.0].height) != output);
        sized.sort_by_key(|(_, used)| std::cmp::Reverse(*used));
        let mut gone = Vec::new();
        self.transparent = kept;
        for (rank, (image, used)) in sized.into_iter().enumerate() {
            if rank >= MAX_SIZED_TRANSPARENT || old(used) {
                gone.push(image);
            } else {
                self.transparent.push((image, used));
            }
        }
        for image in gone {
            self.images.release(image.0);
        }
    }

    /// How many transparent images are kept, of any size. For tests and diagnostics.
    pub fn transparent_images(&self) -> usize {
        self.transparent.len()
    }

    /// The factor a parameter measured in pixels takes on images of the size being made: 1 at the
    /// output size, more on a layer canvas larger than the output, so an effect looks as it did on
    /// a canvas of the output size (tạm, chờ user duyệt). The geometric mean of the two sides.
    fn pixel_factor(&self) -> f64 {
        if (self.width, self.height) == self.output {
            return 1.0;
        }
        let across = f64::from(self.width) / f64::from(self.output.0.max(1));
        let down = f64::from(self.height) / f64::from(self.output.1.max(1));
        (across * down).sqrt()
    }

    /// `effects` with their parameters measured in pixels ([`pixel_params_of`]) times
    /// [`Self::pixel_factor`]; borrowed as they are at the output size. An effect limited to a
    /// region is left alone: its region is already measured on the image (see [`region_of`]).
    fn with_pixels_scaled<'e>(&mut self, effects: &'e [ProjectEffect]) -> Result<Cow<'e, [ProjectEffect]>, String> {
        let factor = self.pixel_factor();
        if factor == 1.0 || effects.iter().all(|effect| effect.region.is_some()) {
            return Ok(Cow::Borrowed(effects));
        }
        let mut scaled = effects.to_vec();
        for effect in scaled.iter_mut().filter(|effect| effect.region.is_none()) {
            let params = match self.pixel_params.get(&effect.package) {
                Some(params) => params.clone(),
                None => {
                    let path = package_path(&self.paths, &effect.package)?;
                    let package = Package::open(&path).map_err(|e| format!("package {}: {e}", effect.package))?;
                    let params: Arc<[PixelParam]> = pixel_params_of(&package.manifest).into();
                    self.pixel_params.insert(effect.package.clone(), params.clone());
                    params
                }
            };
            scale_pixel_params(&mut effect.params, &params, factor);
        }
        Ok(Cow::Owned(scaled))
    }

    /// Draws `picture`, a full-frame image of a source of display aspect `source_aspect` (width over height, sample aspect ratio applied), where `transform` says, on a
    /// transparent image. Gives `picture` back when it needs no moving, the usual case, at no cost, unless
    /// `through_alpha` says it has see-through parts, whose colours only count through their alpha.
    /// The overlay mixes with the zero colour of the transparent image, so the result is premultiplied.
    /// `margin` is the picture's room past its middle, which `transform` places (see
    /// [`StillImage::margin`]).
    fn place(&mut self, picture: ImageId, transform: ClipTransform, source_aspect: f64, margin: (f64, f64), through_alpha: bool, info: &FrameInfo) -> Result<ImageId, String> {
        let placed = self.place_blurred(picture, transform, source_aspect, margin, through_alpha, info)?;
        // The crop cuts what the clip finally draws, blur included, so nothing spills past it. It is
        // measured on the clip's box as placed now, so it moves with the clip. A stabilized picture
        // is cut by its box the same way (see [`ClipTransform::cut_rect`]).
        let Some(rect) = transform.cut_rect(f64::from(self.width) / f64::from(self.height), source_aspect) else {
            return Ok(placed);
        };
        match self.crop(placed, rect, info) {
            Ok(cropped) => Ok(cropped),
            Err(message) => {
                self.release_image(placed);
                Err(message)
            }
        }
    }

    /// The part of `picture` inside `rect` (in parts of the frame), premultiplied on transparent;
    /// `picture` is released once the result is made, and stays the caller's on an error.
    fn crop(&mut self, picture: ImageId, rect: engine::PlacedRect, info: &FrameInfo) -> Result<ImageId, String> {
        let premultiplied = self.images[picture.0].premultiplied;
        let cropper = match &mut self.cropper {
            Some(cropper) => cropper,
            empty => empty.insert(load_cropper(&self.gpu.context)?),
        };
        for (name, value) in [("x", rect.x), ("y", rect.y), ("width", rect.width), ("height", rect.height), ("premultiplied", if premultiplied { 1.0 } else { 0.0 })] {
            cropper.set_param(name, &[value]).map_err(|e| format!("crop.{name}: {e}"))?;
        }
        let output = self.acquire()?;
        let cropper = self.cropper.as_mut().expect("built above");
        let mut inputs = [self.images[picture.0].frame()];
        if let Err(message) = Self::run_graph(&self.gpu, cropper, &mut inputs, &mut self.images, output, info) {
            self.release_image(output);
            return Err(message);
        }
        self.images[picture.0].fence_value = inputs[0].fence_value;
        self.images[output.0].premultiplied = true;
        self.release_image(picture);
        Ok(output)
    }

    /// [`Self::place`] without the crop.
    fn place_blurred(&mut self, picture: ImageId, transform: ClipTransform, source_aspect: f64, margin: (f64, f64), through_alpha: bool, info: &FrameInfo) -> Result<ImageId, String> {
        let placed = self.place_sharp(picture, transform, source_aspect, margin, through_alpha, info)?;
        let radius = blur_pixels(transform.blur, self.height);
        if !(radius >= MIN_BLUR_PIXELS) || self.blur_unavailable {
            return Ok(placed);
        }
        // A picture with no opacity or no size draws nothing, so blurring it is wasted work.
        let rect = transform.rect(f64::from(self.width) / f64::from(self.height), source_aspect);
        if !(rect.width > 0.0 && rect.height > 0.0 && transform.opacity > 0.0) {
            return Ok(placed);
        }
        if self.blurrer.is_none() {
            match load_blur(&self.gpu.context, &self.paths) {
                Ok(blurrer) => self.blurrer = Some(blurrer),
                Err(message) => {
                    // Draw unblurred rather than fail the render, and say so once.
                    eprintln!("blur: the gaussian blur package could not be loaded, clips draw unblurred: {message}");
                    self.blur_unavailable = true;
                    return Ok(placed);
                }
            }
        }
        match self.blur(placed, radius, info) {
            Ok(blurred) => Ok(blurred),
            Err(message) => {
                self.release_image(placed);
                Err(message)
            }
        }
    }

    /// Blurs `image`, a full-frame picture, by `radius` pixels, and lets go of it.
    fn blur(&mut self, image: ImageId, radius: f64, info: &FrameInfo) -> Result<ImageId, String> {
        let blurrer = self.blurrer.as_mut().expect("loaded by place");
        blurrer.set_param("radius", &[radius]).map_err(|e| format!("blur.radius: {e}"))?;
        let output = self.acquire()?;
        let blurrer = self.blurrer.as_mut().expect("loaded by place");
        let mut inputs = [self.images[image.0].frame()];
        if let Err(message) = Self::run_graph(&self.gpu, blurrer, &mut inputs, &mut self.images, output, info) {
            self.release_image(output);
            return Err(message);
        }
        self.images[image.0].fence_value = inputs[0].fence_value;
        self.images[output.0].premultiplied = self.images[image.0].premultiplied;
        self.release_image(image);
        Ok(output)
    }

    /// Hides `region` of `base` (or of a black frame when it is [`BLANK_IMAGE`]) into a new image;
    /// `base` stays the caller's. A blur or blocks of a black frame change nothing, so those give
    /// [`BLANK_IMAGE`] back. `stretch` is how many pixels of the picture the frame holds one frame
    /// pixel is across, the picture's pixels counted at the frame's height (see
    /// [`picture_stretch`]); 1 for a region of the frame itself.
    fn hide(&mut self, base: ImageId, region: &CensorRegion, stretch: f64, info: &FrameInfo) -> Result<ImageId, String> {
        self.hide_with(base, region, stretch, info, None)
    }

    /// [`Self::hide`], or with `given`: `given` shows inside the region instead of a hidden copy
    /// of `base` (the caller still releases `given`; the mode of the region is not read).
    fn hide_with(&mut self, base: ImageId, region: &CensorRegion, stretch: f64, info: &FrameInfo, given: Option<ImageId>) -> Result<ImageId, String> {
        let stretch = if stretch.is_finite() && stretch > 0.0 { stretch } else { 1.0 };
        if region.shape == RegionShape::Polygon && engine::polygon::polygon_problem(&region.points).is_some() {
            // Validation keeps such polygons out of a project, so this is no case to log each
            // frame: the region hides nothing rather than its whole box. Opacity 0 passes the
            // picture through into a new image, as the caller expects.
            if base == BLANK_IMAGE {
                return Ok(BLANK_IMAGE);
            }
            let nothing = CensorRegion { shape: RegionShape::Rect, points: Vec::new(), opacity: 0.0, mode: CensorMode::Solid { color: [0, 0, 0, 0] }, ..region.clone() };
            return self.hide_with(base, &nothing, stretch, info, None);
        }
        // A region scaled to nothing (its quad flat) hides nothing, as a layer at scale 0 draws nothing.
        if region.quad.is_some_and(|quad| engine::tracker::homography::quad_area(&quad.map(|[x, y]| [x * f64::from(self.width) * stretch, y * f64::from(self.height)])) < 1.0e-6) {
            if base == BLANK_IMAGE {
                return Ok(BLANK_IMAGE);
            }
            let nothing = CensorRegion { quad: None, shape: RegionShape::Rect, points: Vec::new(), opacity: 0.0, mode: CensorMode::Solid { color: [0, 0, 0, 0] }, ..region.clone() };
            return self.hide_with(base, &nothing, stretch, info, None);
        }
        let (width, height) = (self.width, self.height);
        // Strengths are in pixels of a 1080-line frame.
        let scale = f64::from(height) / 1080.0;
        let blank = base == BLANK_IMAGE;
        if blank && given.is_none() && !matches!(region.mode, CensorMode::Solid { .. }) {
            return Ok(BLANK_IMAGE);
        }
        let picture = if blank { self.transparent_image()? } else { base };
        let premultiplied = !blank && self.images[picture.0].premultiplied;
        let mut color = [0.0; 4];
        let (mode, block, hidden) = match region.mode {
            _ if given.is_some() => (0.0, 1.0, None),
            CensorMode::Blur { radius } => {
                let pixels = radius * scale;
                let hidden = if pixels >= MIN_BLUR_PIXELS { Some(self.blurred_copy(picture, pixels, info)?) } else { None };
                (0.0, 1.0, hidden)
            }
            CensorMode::Pixelate { block } => (1.0, (block * scale).max(1.0), None),
            CensorMode::Solid { color: rgba } => {
                let alpha = f64::from(rgba[3]) / 255.0;
                let part = |value: u8| f64::from(value) / 255.0 * if premultiplied { alpha } else { 1.0 };
                color = [part(rgba[0]), part(rgba[1]), part(rgba[2]), alpha];
                (2.0, 1.0, None)
            }
        };
        let release_hidden = |this: &mut Self| {
            if let Some(hidden) = hidden {
                this.release_image(hidden);
            }
        };
        let polygon = region.shape == RegionShape::Polygon && engine::polygon::polygon_problem(&region.points).is_none();
        let points = if polygon {
            match self.polygon_points(&region.points) {
                Ok(index) => Some(index),
                Err(message) => {
                    release_hidden(self);
                    return Err(message);
                }
            }
        } else {
            None
        };
        let point_count = if polygon { region.points.len() as f64 } else { 0.0 };
        // A quad with no convex shape is an error, never the bounding box in its place.
        let warp = match region.quad {
            None => None,
            Some(quad) => match pin_params(&quad, f64::from(width) * stretch / f64::from(height)) {
                Some(h) => Some((quad, h)),
                None => {
                    release_hidden(self);
                    return Err(format!("the censor region lands on corners that make no convex shape: {quad:?}"));
                }
            },
        };
        let mixer = match &mut self.censor_mixer {
            Some(mixer) => mixer,
            empty => match load_censor_mixer(&self.gpu.context) {
                Ok(mixer) => empty.insert(mixer),
                Err(message) => {
                    release_hidden(self);
                    return Err(message);
                }
            },
        };
        // A region in perspective is the box warped onto its quadrilateral: the shader takes each
        // pixel back into the box through the inverse homography, and measures the edge in pixels
        // of a box the mean size of the quadrilateral's sides. The bounding box of the corners
        // stands for the box where only a middle is wanted (the grid of the blocks).
        let (rect, rotation, box_size) = match warp {
            Some((quad, _)) => {
                let side = |a: [f64; 2], b: [f64; 2]| ((b[0] - a[0]) * f64::from(width) * stretch).hypot((b[1] - a[1]) * f64::from(height));
                let size = ((side(quad[0], quad[1]) + side(quad[3], quad[2])) / 2.0, (side(quad[0], quad[3]) + side(quad[1], quad[2])) / 2.0);
                let (left, right) = quad.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, r), c| (l.min(c[0]), r.max(c[0])));
                let (top, bottom) = quad.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(t, b), c| (t.min(c[1]), b.max(c[1])));
                (PlacedRect { x: left, y: top, width: right - left, height: bottom - top }, 0.0, size)
            }
            None => (region.rect, region.rotation, (region.rect.width * f64::from(width) * stretch, region.rect.height * f64::from(height))),
        };
        let mut feather = region.feather.clamp(0.0, 1.0) * box_size.0.min(box_size.1) / 2.0;
        if polygon {
            // A thin polygon is nearer its edge everywhere than half the box: a soft edge past
            // its deepest point would leave even its middle partly shown.
            feather = feather.min(engine::polygon::inner_radius(&region.points, box_size));
        }
        let h = warp.map_or([0.0; 9], |(_, h)| h);
        let numbers = [
            ("x", rect.x), ("y", rect.y), ("width", rect.width.max(0.0)), ("height", rect.height.max(0.0)), ("rotation", rotation), ("feather", feather),
            ("quad", if warp.is_some() { 1.0 } else { 0.0 }), ("quad_width", box_size.0.max(0.0)), ("quad_height", box_size.1.max(0.0)),
            ("h0", h[0]), ("h1", h[1]), ("h2", h[2]), ("h3", h[3]), ("h4", h[4]), ("h5", h[5]), ("h6", h[6]), ("h7", h[7]), ("h8", h[8]),
            ("ellipse", if region.shape == RegionShape::Ellipse { 1.0 } else { 0.0 }), ("opacity", region.opacity.clamp(0.0, 1.0)), ("mode", mode), ("block", block),
            ("red", color[0]), ("green", color[1]), ("blue", color[2]), ("alpha", color[3]), ("blank", if blank { 1.0 } else { 0.0 }),
            ("stretch", stretch), ("count", point_count),
        ];
        for (name, value) in numbers {
            if let Err(e) = mixer.set_param(name, &[value]) {
                release_hidden(self);
                return Err(format!("censor mix.{name}: {e}"));
            }
        }
        let output = match self.acquire() {
            Ok(output) => output,
            Err(message) => {
                release_hidden(self);
                return Err(message);
            }
        };
        let second = given.or(hidden).unwrap_or(picture);
        let mixer = self.censor_mixer.as_mut().expect("built above");
        // A shape that is no polygon reads no points; the picture stands in for the row.
        let third = match points {
            Some(index) => self.censor_points[index].1.frame(),
            None => self.images[picture.0].frame(),
        };
        let mut inputs = [self.images[picture.0].frame(), self.images[second.0].frame(), third];
        let result = Self::run_graph(&self.gpu, mixer, &mut inputs, &mut self.images, output, info);
        self.images[picture.0].fence_value = inputs[0].fence_value.max(inputs[1].fence_value);
        self.images[second.0].fence_value = self.images[second.0].fence_value.max(inputs[1].fence_value);
        match points {
            Some(index) => self.censor_points[index].1.fence_value = self.censor_points[index].1.fence_value.max(inputs[2].fence_value),
            None => self.images[picture.0].fence_value = self.images[picture.0].fence_value.max(inputs[2].fence_value),
        }
        release_hidden(self);
        if let Err(message) = result {
            self.release_image(output);
            return Err(message);
        }
        self.images[output.0].premultiplied = premultiplied;
        Ok(output)
    }

    /// The index in [`Self::censor_points`] of the row holding `points`, uploaded when it is not
    /// there yet. A few rows are kept, so several polygon regions do not upload each frame.
    fn polygon_points(&mut self, points: &[[f64; 2]]) -> Result<usize, String> {
        let rgba = crate::censor_mix::points_row(points);
        if let Some(index) = self.censor_points.iter().position(|(row, _)| *row == rgba) {
            let kept = self.censor_points.remove(index);
            self.censor_points.push(kept);
            return Ok(self.censor_points.len() - 1);
        }
        let picture = StillPicture { width: crate::censor_mix::POINTS_WIDTH, height: 1, rgba: rgba.clone(), has_alpha: true };
        let image = Image::upload(&self.gpu, &picture)?;
        if self.censor_points.len() >= CENSOR_POINT_ROWS {
            // The oldest row; a read of it may still run, which the wrappers keep alive (see [`Image::idle`]).
            self.censor_points.remove(0);
        }
        self.censor_points.push((rgba, image));
        Ok(self.censor_points.len() - 1)
    }

    /// A blurred copy of `image` by `radius` pixels; `image` stays the caller's. A radius past what
    /// the blur package takes runs it several times, which adds up as the square root of the sum of
    /// the squares.
    fn blurred_copy(&mut self, image: ImageId, radius: f64, info: &FrameInfo) -> Result<ImageId, String> {
        if self.blurrer.is_none() {
            self.blurrer = Some(load_blur(&self.gpu.context, &self.paths)?);
        }
        let passes = (radius / MAX_BLUR_PASS).powi(2).ceil().clamp(1.0, MAX_BLUR_PASSES);
        let each = (radius / passes.sqrt()).min(MAX_BLUR_PASS);
        let mut current = image;
        for _ in 0..passes as u32 {
            let blurrer = self.blurrer.as_mut().expect("loaded above");
            let step = blurrer.set_param("radius", &[each]).map_err(|e| format!("blur.radius: {e}")).and_then(|()| self.acquire());
            let output = match step {
                Ok(output) => output,
                Err(message) => {
                    if current != image {
                        self.release_image(current);
                    }
                    return Err(message);
                }
            };
            let blurrer = self.blurrer.as_mut().expect("loaded above");
            let mut inputs = [self.images[current.0].frame()];
            let result = Self::run_graph(&self.gpu, blurrer, &mut inputs, &mut self.images, output, info);
            self.images[current.0].fence_value = inputs[0].fence_value;
            self.images[output.0].premultiplied = self.images[image.0].premultiplied;
            if current != image {
                self.release_image(current);
            }
            if let Err(message) = result {
                self.release_image(output);
                return Err(message);
            }
            current = output;
        }
        Ok(current)
    }

    /// [`Self::place`] without the blur.
    fn place_sharp(&mut self, picture: ImageId, transform: ClipTransform, source_aspect: f64, margin: (f64, f64), through_alpha: bool, info: &FrameInfo) -> Result<ImageId, String> {
        if let Some(layout) = transform.layout {
            return self.place_laid_out(picture, layout, transform, source_aspect, margin, through_alpha, info);
        }
        let (width, height) = (self.width, self.height);
        let mut rect = with_margin(transform.rect(f64::from(width) / f64::from(height), source_aspect), margin);
        let mut transform = transform;
        // A picture with no size (a zoom at its first frame) or no opacity draws nothing. The shaders
        // divide by the size, so it is drawn as a full-frame picture at no opacity instead.
        if !(rect.width > 0.0 && rect.height > 0.0 && transform.opacity > 0.0) {
            rect = engine::PlacedRect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 };
            transform.opacity = 0.0;
            transform.rotates = false;
        }
        // A corner pinned picture (an overlay following a planar track in perspective) is warped
        // to its four corners; corners that make no convex quad fall back to its placed rectangle.
        if transform.opacity > 0.0 {
            let aspect = f64::from(width) / f64::from(height);
            let unfollowed = with_margin(transform.unfollowed_rect(aspect, source_aspect), margin);
            if let Some(params) = transform.pinned_corners(unfollowed, aspect).and_then(|corners| pin_params(&corners, aspect)) {
                return self.place_pinned(picture, params, transform.opacity, info);
            }
            // A stabilized picture is moved inside its own space, so it is drawn on its corners.
            if transform.pin.is_none() {
                let placed = transform.rect(aspect, source_aspect);
                if let Some(corners) = transform.stabilized_corners(placed, aspect, margin) {
                    let params = pin_params(&corners, aspect).ok_or_else(|| format!("the stabilized picture lands on corners that make no convex shape: {corners:?}"))?;
                    return self.place_pinned(picture, params, transform.opacity, info);
                }
            }
        }
        if rect.fills_frame(width, height) && !through_alpha && transform.opacity >= 1.0 && !transform.rotates {
            return Ok(picture);
        }
        // A clip that turns at any moment takes this path at every frame, so the way it is drawn does
        // not change at the frames where it happens to be upright.
        if transform.rotates {
            return self.place_rotated(picture, rect, transform, info);
        }
        let background = self.transparent_image()?;
        for (name, value) in [("x", rect.x), ("y", rect.y), ("scale", rect.width), ("height", rect.height), ("opacity", transform.opacity)] {
            self.placer.set_param(name, &[value]).map_err(|e| format!("overlay.{name}: {e}"))?;
        }
        let output = self.acquire()?;
        let mut inputs = [self.images[background.0].frame(), self.images[picture.0].frame()];
        if let Err(message) = Self::run_graph(&self.gpu, &mut self.placer, &mut inputs, &mut self.images, output, info) {
            self.release_image(output);
            return Err(message);
        }
        self.images[background.0].fence_value = inputs[0].fence_value;
        self.images[picture.0].fence_value = inputs[1].fence_value;
        self.images[output.0].premultiplied = true;
        self.release_image(picture);
        Ok(output)
    }

    /// [`Self::place_sharp`] of a picture laid out by the layer model (see
    /// [`engine::layer_render::PictureLayout`]): drawn on the four corners the layout gives, after a
    /// first pass that cuts the crop of its source. A layout that puts the picture on the whole
    /// image, opaque, gives the picture back at no cost (the fast path of a layer of the output
    /// frame).
    #[allow(clippy::too_many_arguments)]
    fn place_laid_out(&mut self, picture: ImageId, layout: engine::layer_render::PictureLayout, transform: ClipTransform, source_aspect: f64, margin: (f64, f64), through_alpha: bool, info: &FrameInfo) -> Result<ImageId, String> {
        let aspect = f64::from(self.width) / f64::from(self.height);
        let resolved = layout.resolve(&transform, source_aspect, margin);
        let opacity = transform.opacity.clamp(0.0, 1.0);
        let square = resolved.corners.map(|[x, y]| [x * aspect, y]);
        // Every check that can fail comes before the first pass, which gives `picture` back.
        // A picture of no size (a zoom from nothing) or no opacity draws nothing: the shader is
        // given the whole image at no opacity instead.
        let (params, opacity) = if opacity <= 0.0 || engine::tracker::homography::quad_area(&square).abs() < 1e-12 {
            (pin_params(&engine::layer_render::UNIT_CORNERS, aspect).expect("the unit square is convex"), 0.0)
        } else {
            let params = pin_params(&resolved.corners, aspect).ok_or_else(|| format!("the picture lands on corners that make no convex shape: {:?}", resolved.corners))?;
            (params, opacity)
        };
        let mut picture = picture;
        let mut through_alpha = through_alpha;
        if let Some(cut) = resolved.cut {
            let cut = pin_params(&cut, aspect).ok_or_else(|| format!("the crop of the source gives no picture: {cut:?}"))?;
            // A picture of another size (a layer canvas placed on its parent) is cut at its own
            // size, so it is brought down to the parent's once, by the pass below.
            let made = (self.width, self.height);
            (self.width, self.height) = (self.images[picture.0].width, self.images[picture.0].height);
            let cut_picture = self.place_pinned(picture, cut, 1.0, info);
            (self.width, self.height) = made;
            picture = cut_picture?;
            through_alpha = true;
        }
        // The fast path gives the picture back as it is, so only when it is of the size being made.
        let same_size = (self.images[picture.0].width, self.images[picture.0].height) == (self.width, self.height);
        if same_size && engine::layer_render::is_unit(&resolved.corners) && opacity >= 1.0 && !through_alpha {
            return Ok(picture);
        }
        self.place_pinned(picture, params, opacity, info)
    }

    /// Draws `picture` with its corners pinned where `params` say (see [`pin_params`]), in
    /// premultiplied colours on transparent.
    fn place_pinned(&mut self, picture: ImageId, params: [f64; 9], opacity: f64, info: &FrameInfo) -> Result<ImageId, String> {
        // A picture of another size (a layer canvas larger than its parent's images) is written at
        // the size of the images being made through a first input of that size.
        let sized = (self.images[picture.0].width, self.images[picture.0].height) != (self.width, self.height);
        let slot = if sized { &mut self.sized_pinner } else { &mut self.pinner };
        let pinner = match slot {
            Some(pinner) => pinner,
            empty => empty.insert(if sized { load_sized_pinner(&self.gpu.context)? } else { load_pinner(&self.gpu.context)? }),
        };
        for (index, value) in params.iter().enumerate() {
            pinner.set_param(&format!("h{index}"), &[*value]).map_err(|e| format!("pinned place.h{index}: {e}"))?;
        }
        pinner.set_param("opacity", &[opacity]).map_err(|e| format!("pinned place.opacity: {e}"))?;
        // The first input is only read for its size, so any pool image of that size does.
        let frame = if sized { Some(self.acquire()?) } else { None };
        let output = match self.acquire() {
            Ok(output) => output,
            Err(message) => {
                frame.into_iter().for_each(|frame| self.release_image(frame));
                return Err(message);
            }
        };
        let pinner = if sized { self.sized_pinner.as_mut() } else { self.pinner.as_mut() }.expect("built above");
        let mut inputs: Vec<D3d12Frame> = frame.iter().chain([&picture]).map(|image| self.images[image.0].frame()).collect();
        let result = Self::run_graph(&self.gpu, pinner, &mut inputs, &mut self.images, output, info);
        if let Some(frame) = frame {
            self.images[frame.0].fence_value = self.images[frame.0].fence_value.max(inputs[0].fence_value);
            self.release_image(frame);
        }
        if let Err(message) = result {
            self.release_image(output);
            return Err(message);
        }
        self.images[picture.0].fence_value = inputs[inputs.len() - 1].fence_value;
        self.images[output.0].premultiplied = true;
        self.release_image(picture);
        Ok(output)
    }

    /// Draws `picture` turned around the middle of `rect`, in premultiplied colours on transparent.
    fn place_rotated(&mut self, picture: ImageId, rect: engine::PlacedRect, transform: ClipTransform, info: &FrameInfo) -> Result<ImageId, String> {
        let rotator = match &mut self.rotator {
            Some(rotator) => rotator,
            empty => empty.insert(load_rotator(&self.gpu.context)?),
        };
        for (name, value) in [("x", rect.x), ("y", rect.y), ("width", rect.width), ("height", rect.height), ("rotation", transform.rotation), ("opacity", transform.opacity)] {
            rotator.set_param(name, &[value]).map_err(|e| format!("rotated place.{name}: {e}"))?;
        }
        let output = self.acquire()?;
        let rotator = self.rotator.as_mut().expect("built above");
        let mut inputs = [self.images[picture.0].frame()];
        if let Err(message) = Self::run_graph(&self.gpu, rotator, &mut inputs, &mut self.images, output, info) {
            self.release_image(output);
            return Err(message);
        }
        self.images[picture.0].fence_value = inputs[0].fence_value;
        self.images[output.0].premultiplied = true;
        self.release_image(picture);
        Ok(output)
    }

    /// `output` if wgpu reported nothing, otherwise an error, with `output` given back.
    fn checked_output(&mut self, output: ImageId) -> Result<ImageId, RenderError> {
        let check = self.gpu.check_errors();
        keep_output_unless(check, output, |image| self.release_image(image))
    }

    fn release_image(&mut self, image: ImageId) {
        if image != BLANK_IMAGE {
            self.images.release(image.0);
        }
    }
}

/// `output` when `check` passed. Otherwise the image goes to `release`, because the caller gets no
/// handle to release (the contract of [`Compositor`]).
fn keep_output_unless<I>(check: Result<(), String>, output: I, release: impl FnOnce(I)) -> Result<I, RenderError> {
    match check {
        Ok(()) => Ok(output),
        Err(message) => {
            release(output);
            Err(RenderError(message))
        }
    }
}

/// Reads the input of a clip, then takes its output image. The input comes first: an unusable frame
/// must not cost an image, which nothing could give back.
fn input_then_output<F, I>(input: impl FnOnce() -> Result<F, String>, output: impl FnOnce() -> Result<I, String>) -> Result<(F, I), String> {
    let input = input()?;
    Ok((input, output()?))
}

fn package_path(paths: &ProjectPaths, package: &str) -> Result<std::path::PathBuf, String> {
    paths.package_path(package).ok_or_else(|| format!("package {package} not found"))
}

fn open_effect(context: &Arc<GpuContext>, path: &Path, package: &str) -> Result<Effect, String> {
    let opened = Package::open(path).map_err(|e| format!("package {package}: {e}"))?;
    Effect::new(context.clone(), opened).map_err(|e| format!("package {package}: {e}"))
}

/// `scale` to the project size, then the clip's effects, as one graph, and which clock parameters
/// each effect declares.
/// With `restore_alpha`, the scaled source also goes around the effects, and their result takes its alpha.
/// `turns`: clockwise quarter turns of the source, done right after the scale (see
/// [`crate::orientation::turn_effect`]).
fn build_clip_graph(context: &Arc<GpuContext>, paths: &ProjectPaths, width: u32, height: u32, effects: &[ProjectEffect], restore_alpha: bool, turns: u8) -> Result<(EffectGraph, Vec<ClockParams>), String> {
    let scale_package = package_path(paths, "packages/gpufx/ffmpeg/scale")?;
    let mut pending = Vec::with_capacity(effects.len() + 2);
    // Scaled to the turned size, so the turn after it lands exactly on `width` x `height`.
    let (scaled_width, scaled_height) = crate::orientation::turned_size(width, height, turns);
    let mut scale = open_effect(context, &scale_package, "scale")?;
    scale.params_mut().set("w", &[f64::from(scaled_width)]).map_err(|e| format!("scale.w: {e}"))?;
    scale.params_mut().set("h", &[f64::from(scaled_height)]).map_err(|e| format!("scale.h: {e}"))?;
    pending.push(("scale".to_owned(), scale));
    if turns % 4 != 0 {
        pending.push(("turn".to_owned(), crate::orientation::turn_effect(context, turns)?));
    }
    // The items that bring the source to the frame: the scale, and the turn when there is one.
    let lead = pending.len();
    let mut clocks = Vec::with_capacity(effects.len());
    for (index, project_effect) in effects.iter().enumerate() {
        let path = package_path(paths, &project_effect.package)?;
        let mut effect = open_effect(context, &path, &project_effect.package)?;
        let clock = clock_params(effect.package());
        apply_params(&mut effect, &project_effect.package, &project_effect.params, &clock.driven())?;
        clocks.push(clock);
        pending.push((format!("fx{index}"), effect));
    }
    let chain = |range: std::ops::Range<usize>| range.map(|i| format!("e{i}")).collect::<Vec<_>>().join("|");
    let text = if restore_alpha {
        let last = pending.len();
        let graph = format!("[0]{}[scaled]; [scaled]split[picture][matte]; [picture]{}[done]; [done][matte]e{last}", chain(0..lead), chain(lead..last));
        pending.push(("alpha".to_owned(), restore_alpha_effect(context)?));
        graph
    } else {
        chain(0..pending.len())
    };
    let mut pending = pending.into_iter();
    let graph = EffectGraph::parse(&text, |_| Ok(pending.next().expect("one effect per item"))).map_err(|e| format!("building the clip graph failed: {e}"))?;
    Ok((graph, clocks))
}

/// With `matted`, the transition also runs on the mattes of both sides (their alphas as grey, solid)
/// and the result takes the mixed matte as its alpha. A transition that writes an alpha of one so
/// mixes the alphas as it mixes the premultiplied colours: a wipe shows each side's alpha where it
/// shows that side, a dissolve blends them, and opacity or the empty corners of a turned clip stay.
/// Its parameters are then `transition.<name>` and `mattes.<name>`.
fn build_transition_graph(context: &Arc<GpuContext>, paths: &ProjectPaths, package: &str, params: &Map<String, Value>, matted: bool) -> Result<EffectGraph, String> {
    let path = package_path(paths, package)?;
    let open = || -> Result<Effect, String> {
        let mut effect = open_effect(context, &path, package)?;
        apply_params(&mut effect, package, params, &["progress"])?;
        Ok(effect)
    };
    let mut transition = Some(open()?);
    if !matted {
        return EffectGraph::parse("transition", |name| Ok((name.to_owned(), transition.take().expect("one effect")))).map_err(|e| format!("package {package}: {e}"));
    }
    let mut items = HashMap::from([
        ("mattes", open()?),
        ("matte_a", alpha_matte_effect(context)?),
        ("matte_b", alpha_matte_effect(context)?),
        ("alpha", matte_alpha_effect(context)?),
    ]);
    let text = "[0]split[a][a_side]; [1]split[b][b_side]; [a_side]matte_a[a_matte]; [b_side]matte_b[b_matte]; [a][b]transition[mixed]; [a_matte][b_matte]mattes[matte]; [mixed][matte]alpha";
    EffectGraph::parse(text, |name| {
        let effect = if name == "transition" { transition.take() } else { items.remove(name) };
        Ok((name.to_owned(), effect.expect("one effect per item")))
    })
    .map_err(|e| format!("package {package}: {e}"))
}

/// The names `param` has in a transition graph: one per run of the transition.
fn transition_param_names(matted: bool, param: &str) -> Vec<String> {
    if matted { vec![format!("transition.{param}"), format!("mattes.{param}")] } else { vec![param.to_owned()] }
}

/// Whether `graph` writes an alpha where its inputs have none: tried on transparent images, one per
/// input, every pixel of the result is at least half opaque. A graph that keeps alpha, or moves it or
/// paints only some of the picture, leaves see-through pixels. A picture effect that fails on such a
/// small image says yes: its result would be better cut by the source's alpha than a solid block.
fn writes_alpha(gpu: &Gpu, graph: &mut EffectGraph, input_count: usize, info: &FrameInfo) -> bool {
    // An error from before the trial belongs to the real frame, which is going to fail with it.
    if gpu.check_errors().is_err() {
        return true;
    }
    let mut probe = || -> Result<bool, String> {
        let side = ALPHA_PROBE_SIDE;
        let sources = (0..input_count).map(|_| Image::create(gpu, side, side)).collect::<Result<Vec<_>, _>>()?;
        let mut inputs: Vec<D3d12Frame> = sources.iter().map(|image| image.frame()).collect();
        let mut outputs = [Image::create(gpu, side, side)?];
        D3d12Compositor::run_graph(gpu, graph, &mut inputs, &mut outputs, ImageId(0), info)?;
        outputs[0].wait()?;
        let buffer = readback_buffer(gpu, side, side);
        let mut rgba = Vec::new();
        outputs[0].read_rgba(gpu, &buffer, &mut rgba)?;
        gpu.check_errors()?;
        Ok(rgba.chunks_exact(4).all(|pixel| pixel[3] >= 128))
    };
    let result = probe();
    // Whatever went wrong in the trial belongs to the trial, not to the next real frame.
    gpu.take_error();
    result.unwrap_or(true)
}

/// The region effect `effect` hides through `region`, in parts of the picture before it is placed.
/// The package's strength is in output pixels; a region counts in pixels of a 1080-line frame.
fn region_of(effect: &ProjectEffect, region: EffectRegion, height: u32) -> CensorRegion {
    let to_1080 = 1080.0 / f64::from(height.max(1));
    let mode = match EffectRegion::mode_of(&effect.package, &effect.params).unwrap_or_default() {
        CensorMode::Blur { radius } => CensorMode::Blur { radius: radius * to_1080 },
        CensorMode::Pixelate { block } => CensorMode::Pixelate { block: block * to_1080 },
        solid => solid,
    };
    let rect = PlacedRect { x: region.cx - region.w / 2.0, y: region.cy - region.h / 2.0, width: region.w, height: region.h };
    CensorRegion { rect, rotation: region.angle, shape: region.shape, points: Vec::new(), feather: region.feather, mode, opacity: 1.0, quad: region.corners }
}

/// How many pixels of a picture of `aspect` (width over height) one pixel of a frame of `width` by
/// `height` is across when the picture is stretched over the frame, its pixels counted at the
/// frame's height.
fn picture_stretch(aspect: f64, width: u32, height: u32) -> f64 {
    let stretch = aspect * f64::from(height.max(1)) / f64::from(width.max(1));
    if stretch.is_finite() && stretch > 0.0 { stretch } else { 1.0 }
}

/// `regions`, in parts of a picture of `aspect` without its `margin` (parts of its width and
/// height past each side, see [`StillImage::margin`]), in parts of the whole picture with its
/// margin, with its [`picture_stretch`] over a frame of `width` by `height`.
fn picture_regions(regions: Vec<CensorRegion>, aspect: f64, margin: (f64, f64), width: u32, height: u32) -> (Vec<CensorRegion>, f64) {
    let (across, down) = (1.0 + 2.0 * margin.0, 1.0 + 2.0 * margin.1);
    let whole_aspect = aspect * across / down;
    let regions = regions
        .into_iter()
        .map(|region| {
            if margin == (0.0, 0.0) {
                return region;
            }
            let rect = region.rect;
            let quad = region.quad.map(|quad| quad.map(|[x, y]| [(x + margin.0) / across, (y + margin.1) / down]));
            CensorRegion { rect: PlacedRect { x: (rect.x + margin.0) / across, y: (rect.y + margin.1) / down, width: rect.width / across, height: rect.height / down }, quad, ..region }
        })
        .collect();
    (regions, picture_stretch(whole_aspect, width, height))
}

fn load_overlay(context: &Arc<GpuContext>, paths: &ProjectPaths) -> Result<EffectGraph, String> {
    let path = package_path(paths, "packages/gpufx/ffmpeg/overlay")?;
    let mut effect = open_effect(context, &path, "overlay")?;
    for (name, value) in [("x", 0.0), ("y", 0.0), ("scale", 1.0), ("opacity", 1.0)] {
        effect.params_mut().set(name, &[value]).map_err(|e| format!("overlay.{name}: {e}"))?;
    }
    let mut holder = Some(effect);
    EffectGraph::parse("overlay", |_| Ok(("overlay".to_owned(), holder.take().expect("one effect")))).map_err(|e| format!("overlay graph: {e}"))
}

/// A blur below this many pixels is not drawn at all.
const MIN_BLUR_PIXELS: f64 = 0.5;
/// The largest blur, as a fraction of the frame height, so every resolution clamps alike. The gaussian
/// blur package takes up to 48 pixels, which is this fraction of a 4K frame.
const MAX_BLUR_FRACTION: f64 = 48.0 / 2160.0;

/// The blur radius in pixels of a blur given as a fraction of the frame height.
fn blur_pixels(blur: f64, height: u32) -> f64 {
    blur.min(MAX_BLUR_FRACTION) * f64::from(height)
}

fn load_blur(context: &Arc<GpuContext>, paths: &ProjectPaths) -> Result<EffectGraph, String> {
    let path = package_path(paths, "packages/gpufx/ffmpeg/gaussian-blur")?;
    let mut holder = Some(open_effect(context, &path, "gaussian-blur")?);
    EffectGraph::parse("blur", |_| Ok(("blur".to_owned(), holder.take().expect("one effect")))).map_err(|e| format!("blur graph: {e}"))
}

/// The largest radius one run of the gaussian blur package takes.
const MAX_BLUR_PASS: f64 = 48.0;
/// The most runs of the blur for one censor blur. A larger radius is cut to what this many runs
/// give (`MAX_BLUR_PASS` times the square root of this), a little under 136 pixels.
const MAX_BLUR_PASSES: f64 = 8.0;

/// How many uploaded polygons [`D3d12Compositor::polygon_points`] keeps.
const CENSOR_POINT_ROWS: usize = 8;

fn load_censor_mixer(context: &Arc<GpuContext>) -> Result<EffectGraph, String> {
    let mut holder = Some(censor_mix_effect(context)?);
    EffectGraph::parse("censor", |_| Ok(("censor".to_owned(), holder.take().expect("one effect")))).map_err(|e| format!("censor mix graph: {e}"))
}

fn load_pinner(context: &Arc<GpuContext>) -> Result<EffectGraph, String> {
    let mut holder = Some(pinned_place_effect(context)?);
    EffectGraph::parse("place", |_| Ok(("place".to_owned(), holder.take().expect("one effect")))).map_err(|e| format!("pinned place graph: {e}"))
}

fn load_sized_pinner(context: &Arc<GpuContext>) -> Result<EffectGraph, String> {
    let mut holder = Some(crate::pinned_place::sized_pinned_place_effect(context)?);
    EffectGraph::parse("place", |_| Ok(("place".to_owned(), holder.take().expect("one effect")))).map_err(|e| format!("sized pinned place graph: {e}"))
}

fn load_cropper(context: &Arc<GpuContext>) -> Result<EffectGraph, String> {
    let mut holder = Some(crop_rect_effect(context)?);
    EffectGraph::parse("crop", |_| Ok(("crop".to_owned(), holder.take().expect("one effect")))).map_err(|e| format!("crop graph: {e}"))
}

fn load_rotator(context: &Arc<GpuContext>) -> Result<EffectGraph, String> {
    let mut holder = Some(rotated_place_effect(context)?);
    EffectGraph::parse("place", |_| Ok(("place".to_owned(), holder.take().expect("one effect")))).map_err(|e| format!("rotated place graph: {e}"))
}

impl Compositor for D3d12Compositor {
    type Decoder = SourceDecoder;
    type Image = ImageId;

    fn open_decoder(&mut self, clip: &Clip) -> Result<SourceDecoder, RenderError> {
        if let Some(text) = &clip.text {
            if let Some(words) = engine::clip_words(clip).filter(|words| !words.is_empty()) {
                // One picture per karaoke step, drawn when the step is shown.
                let times = engine::karaoke::step_times(&words);
                return Ok(SourceDecoder::Steps(Arc::new(KaraokeSteps { clip: clip.clone(), words, times, shown: Mutex::new(None), scaled: Mutex::new(None) })));
            }
            // A text whose characters move gets a picture per frame while they move. (With
            // karaoke on, karaoke wins and the characters stay still.)
            if engine::animation_has_per_unit(&clip.animation) {
                return Ok(SourceDecoder::Units(Arc::new(MovingText { clip: clip.clone(), shown: Mutex::new(None) })));
            }
            return self.load_text(clip, text, &[], &[]).map(SourceDecoder::Still).map_err(RenderError);
        }
        let source = clip.source.as_str();
        if is_image_source(source) {
            let path = self.paths.source_path(source);
            return self.open_image(&path).map_err(RenderError);
        }
        if clip.plays_reversed() {
            return self.open_reverse_decoder(source).map(SourceDecoder::Reversed);
        }
        let proxy = self.paths.video_decode_source(source);
        let mut decoder = SequentialDecoder::open(&proxy.as_ref().map_or_else(|| self.paths.source_path(source), |proxy| proxy.path.clone()), self.gpu.raw_device())?;
        if let Some(proxy) = proxy {
            decoder.set_proxy(proxy);
        }
        decoder.set_fast_preview(self.fast_preview.clone());
        // The mix runs on the compositor's queue: it waits there for the decodes, not the CPU.
        decoder.set_wait_queue(self.gpu.raw_queue().map_err(RenderError)?);
        if let Some((flag, grace)) = &self.abort {
            decoder.set_abort(flag.clone(), *grace);
            decoder.set_abort_policy(self.closing.clone(), Some(self.publish_clock.clone()));
        } else {
            decoder.set_abort_policy(self.closing.clone(), None);
        }
        Ok(SourceDecoder::Video(decoder))
    }

    fn prepare_clip(&mut self, key: ClipKey, frame: &mut <SourceDecoder as Decoder>::Frame, effects: &[ProjectEffect], matte: &ClipMatte, transform: ClipTransform, clock: ClipClock, at: FrameContext) -> Result<ImageId, RenderError> {
        self.resolve_frame(frame, clock).map_err(RenderError)?;
        let info = Self::info(at);
        let matted = if matte.is_off() { None } else { self.matted_picture(key, frame, matte, &info).map_err(RenderError)? };
        let result = self.prepare_picture(key, frame, effects, matted, transform, clock, info, None);
        if let Some(image) = matted {
            self.release_image(image);
        }
        result
    }

    fn transition(&mut self, package: &str, params: &Map<String, Value>, from: ImageId, to: ImageId, progress: Progress, at: FrameContext) -> Result<ImageId, RenderError> {
        self.transition_impl(package, params, from, to, progress, at)
    }

    fn composite(&mut self, base: ImageId, top: ImageId, at: FrameContext) -> Result<ImageId, RenderError> {
        self.composite_impl(base, top, at)
    }

    fn source_aspect(&mut self, source: &str) -> Result<f64, String> {
        measure_source_aspect(&self.paths, source)
    }

    fn censor(&mut self, base: ImageId, region: &CensorRegion, at: FrameContext) -> Result<ImageId, RenderError> {
        let info = Self::info(at);
        let output = self.hide(base, region, 1.0, &info).map_err(RenderError)?;
        if output == BLANK_IMAGE {
            return Ok(output);
        }
        self.checked_output(output)
    }

    fn adjust(&mut self, key: ClipKey, base: ImageId, effects: &[ProjectEffect], transform: ClipTransform, clock: ClipClock, at: FrameContext) -> Result<ImageId, RenderError> {
        // The blank frame has no texture: a black picture stands for it, so an effect that
        // brightens or tints shows over nothing too.
        if base == BLANK_IMAGE {
            let black = CensorRegion { rect: PlacedRect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 }, rotation: 0.0, shape: RegionShape::Rect, points: Vec::new(), feather: 0.0, mode: CensorMode::Solid { color: [0, 0, 0, 255] }, opacity: 1.0, quad: None };
            let black = self.hide(BLANK_IMAGE, &black, 1.0, &Self::info(at)).map_err(RenderError)?;
            if black == BLANK_IMAGE {
                return Err(RenderError("no black picture for an adjustment clip over nothing".to_owned()));
            }
            let result = self.adjust_impl(key, black, effects, transform, clock, at);
            self.release_image(black);
            return result;
        }
        self.adjust_impl(key, base, effects, transform, clock, at)
    }

    fn place_canvas(&mut self, key: ClipKey, image: ImageId, effects: &[ProjectEffect], transform: ClipTransform, clock: ClipClock, at: FrameContext) -> Result<ImageId, RenderError> {
        if image == BLANK_IMAGE {
            return Err(RenderError("a canvas with no picture was placed".to_owned()));
        }
        let mut frame = SourceFrame::Layers(self.images[image.0].composited_top());
        // The effects run on the canvas at its own size, which may be larger than its parent's
        // images (a frame shown larger than the output): only placing it on the parent brings it
        // down, so it is sampled once, at the size it shows.
        let parent = (self.width, self.height);
        let canvas = (self.images[image.0].width, self.images[image.0].height);
        (self.width, self.height) = canvas;
        let placed = self.prepare_picture(key, &mut frame, effects, None, transform, clock, Self::info(at), Some(parent));
        (self.width, self.height) = parent;
        if let SourceFrame::Layers(read) = &frame {
            let image = &mut self.images[image.0];
            image.fence_value = image.fence_value.max(read.fence_value);
        }
        placed
    }

    fn max_image_side(&self) -> Option<u32> {
        Some(self.gpu.device.limits().max_texture_dimension_2d)
    }

    fn set_image_size(&mut self, size: Option<[u32; 2]>) -> Result<(), RenderError> {
        let (width, height) = size.map_or(self.output, |[width, height]| (width, height));
        let most = self.gpu.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > most || height > most {
            return Err(RenderError(format!("a layer canvas of {width} x {height} pixels is past what the GPU makes (1 to {most} on each side)")));
        }
        (self.width, self.height) = (width, height);
        Ok(())
    }

    fn blank(&mut self) -> Result<ImageId, RenderError> {
        self.blank_impl()
    }

    fn read(&mut self, image: ImageId, rgba: &mut Vec<u8>) -> Result<(), RenderError> {
        self.read_impl(image, rgba)
    }

    fn release(&mut self, image: ImageId) {
        self.release_impl(image);
    }

    fn end_frame(&mut self, used: &[ClipKey]) {
        self.end_frame_impl(used);
    }

    fn trim(&mut self) {
        self.trim_impl();
    }
}

impl D3d12Compositor {
    /// [`Compositor::adjust`] on a real image: the clip's effects run on `base` as on the frame of
    /// a still clip, the result is placed with the clip's opacity and drawn over `base`.
    fn adjust_impl(&mut self, key: ClipKey, base: ImageId, effects: &[ProjectEffect], transform: ClipTransform, clock: ClipClock, at: FrameContext) -> Result<ImageId, RenderError> {
        let mut frame = SourceFrame::Canvas(self.images[base.0].frame());
        // The quad of the layout limits the change below; the picture itself stays where it is.
        let top = self.prepare_picture(key, &mut frame, effects, None, ClipTransform { layout: None, ..transform }, clock, Self::info(at), None);
        if let SourceFrame::Canvas(read) = &frame {
            let image = &mut self.images[base.0];
            image.fence_value = image.fence_value.max(read.fence_value);
        }
        let top = top?;
        let result = self.composite_impl(base, top, at);
        self.release_image(top);
        let Some(engine::layer_render::PictureLayout::Quad(quad)) = transform.layout else { return result };
        // The adjustment layer's frame is smaller than the canvas: the change shows inside it
        // only (spec, "Render" step 3).
        let changed = result?;
        let xs = quad.map(|c| c[0]);
        let ys = quad.map(|c| c[1]);
        let (left, top) = (xs.iter().copied().fold(f64::INFINITY, f64::min), ys.iter().copied().fold(f64::INFINITY, f64::min));
        let (right, bottom) = (xs.iter().copied().fold(f64::NEG_INFINITY, f64::max), ys.iter().copied().fold(f64::NEG_INFINITY, f64::max));
        let region = CensorRegion { rect: PlacedRect { x: left, y: top, width: right - left, height: bottom - top }, rotation: 0.0, shape: RegionShape::Rect, points: Vec::new(), feather: 0.0, mode: CensorMode::Blur { radius: 0.0 }, opacity: 1.0, quad: Some(quad) };
        let limited = self.hide_with(base, &region, 1.0, &Self::info(at), Some(changed)).map_err(RenderError);
        self.release_image(changed);
        limited
    }

    /// [`Compositor::prepare_clip`] once the matte, if any, is done: `matted` is the cut-out
    /// picture at the project size that stands for the frame. `placed_at`: the size of the image
    /// the picture is placed on when it is not the size the effects run at (a layer canvas put on
    /// its parent); the caller sets the size back.
    #[allow(clippy::too_many_arguments)]
    fn prepare_picture(&mut self, key: ClipKey, frame: &mut SourceFrame, all_effects: &[ProjectEffect], matted: Option<ImageId>, transform: ClipTransform, clock: ClipClock, info: FrameInfo, placed_at: Option<(u32, u32)>) -> Result<ImageId, RenderError> {
        // An effect limited to a region does not go into the graph: it hides its region of the
        // picture the graph made, before the picture is placed, so the region is in parts of the
        // picture and stays on the clip. Mixing through a shape after the graph is the one step
        // every hiding effect shares, and it is the step censor clips already take.
        // On a layer canvas larger than the output, a parameter in pixels grows with it.
        let all_effects = self.with_pixels_scaled(all_effects).map_err(RenderError)?;
        let all_effects: &[ProjectEffect] = &all_effects;
        let regional: Vec<CensorRegion> = all_effects.iter().filter_map(|effect| Some(region_of(effect, effect.region?, self.height))).collect();
        // The graph's picture is the source (with its margin) stretched over the project frame.
        let (regional, stretch) = picture_regions(regional, frame.display_aspect(), frame.margin(), self.width, self.height);
        let plain: Vec<ProjectEffect> = if regional.is_empty() { Vec::new() } else { all_effects.iter().filter(|effect| effect.region.is_none()).cloned().collect() };
        let effects: &[ProjectEffect] = if regional.is_empty() { all_effects } else { &plain };
        let matted_input = matted.map(|image| self.images[image.0].frame());
        let (input, output) = input_then_output(|| matted_input.map_or_else(|| frame.input(), Ok), || self.acquire())?;
        let (width, height) = (self.width, self.height);
        let source_aspect = frame.display_aspect();
        let margin = frame.margin();
        let has_alpha = matted.is_some() || frame.has_alpha();
        let turns = if matted.is_some() { 0 } else { frame.turns() };
        let mut inputs = [input];
        let (gpu, paths) = (&self.gpu, &self.paths);
        // The input format is part of what a graph was built for.
        let mut shape: Vec<String> = effects.iter().map(|effect| graph_shape(&effect.package, &effect.params)).collect();
        if frame.is_still() {
            shape.push("\0still".to_owned());
        }
        if has_alpha {
            shape.push("\0alpha".to_owned());
        }
        if matted.is_some() {
            shape.push("\0matted".to_owned());
        }
        if turns != 0 {
            shape.push(format!("\0turn{turns}"));
        }
        // The scale of a graph lands on the size it was built for.
        if (width, height) != self.output {
            shape.push(format!("\0size{width}x{height}"));
        }
        let build = || {
            // A clip graph is built once, so this is one trial for one clip, and none for a source without alpha.
            let restore_alpha = has_alpha
                && !effects.is_empty()
                && match build_clip_graph(&gpu.context, paths, ALPHA_PROBE_SIDE, ALPHA_PROBE_SIDE, effects, false, turns) {
                    Ok((mut graph, clocks)) => {
                        let _ = set_clip_clock(&mut graph, &clocks, effects, clock);
                        writes_alpha(gpu, &mut graph, 1, &info)
                    }
                    Err(_) => true,
                };
            build_clip_graph(&gpu.context, paths, width, height, effects, restore_alpha, turns).map(|(graph, clocks)| {
                let applied = clocks.iter().zip(effects).map(|(clock, effect)| clock.user_params(&effect.params).into_owned()).collect();
                ClipGraph { graph, applied, clocks }
            })
        };
        let pads = [(inputs[0].width, inputs[0].height)];
        let (clip_graphs, images) = (&mut self.clip_graphs, &mut self.images);
        let mut render = || -> Result<(), String> {
            let built = clip_graphs.get_or_build(key, shape.as_slice(), &build)?;
            let mut changed = false;
            let mut failure = None;
            for (index, effect) in effects.iter().enumerate() {
                let wanted = built.clocks[index].user_params(&effect.params);
                changed |= built.applied[index] != *wanted;
                if let Err(message) = update_graph_params(&mut built.graph, &format!("fx{index}."), &effect.package, &built.applied[index], &wanted) {
                    failure = Some(message);
                    break;
                }
                built.applied[index].clone_from(&wanted);
            }
            // A failure part way may have left an earlier size parameter changed, and `applied`
            // then hides that from the next frame, so the graph goes as the transition's does.
            if let Some(message) = failure {
                clip_graphs.retain(|entry| entry != key);
                return Err(message);
            }
            if changed && needs_rebuild(gpu, &built.graph, &pads) {
                clip_graphs.retain(|entry| entry != key);
            }
            let built = clip_graphs.get_or_build(key, shape.as_slice(), &build)?;
            set_clip_clock(&mut built.graph, &built.clocks, effects, clock)?;
            Self::run_graph(gpu, &mut built.graph, &mut inputs, images, output, &info)
        };
        let result = render();
        if let Err(e) = result {
            self.release_image(output);
            return Err(RenderError(e));
        }
        if matted.is_none() {
            frame.raise_fence_value(inputs[0].fence_value);
        }
        let mut output = output;
        for region in &regional {
            match self.hide(output, region, stretch, &info) {
                Ok(hidden) => {
                    self.release_image(output);
                    output = hidden;
                }
                Err(message) => {
                    self.release_image(output);
                    return Err(RenderError(message));
                }
            }
        }
        if let Some((width, height)) = placed_at {
            (self.width, self.height) = (width, height);
        }
        let placed = match self.place(output, transform, source_aspect, margin, has_alpha, &info) {
            Ok(placed) => placed,
            Err(message) => {
                self.release_image(output);
                return Err(RenderError(message));
            }
        };
        self.checked_output(placed)
    }

    fn transition_impl(&mut self, package: &str, params: &Map<String, Value>, from: ImageId, to: ImageId, progress: Progress, at: FrameContext) -> Result<ImageId, RenderError> {
        let see_through = self.images[from.0].premultiplied || self.images[to.0].premultiplied;
        let mut graph_key = graph_shape(package, params);
        if see_through {
            graph_key.push_str("\0alpha");
        }
        // A graph is kept for the size of the images it ran on.
        if (self.width, self.height) != self.output {
            graph_key.push_str(&format!("\0size{}x{}", self.width, self.height));
        }
        let info = Self::info(at);
        let value = progress.elapsed.ticks() as f64 / progress.total.ticks() as f64;
        let (width, height) = (self.width, self.height);
        let pads = [(width, height), (width, height)];
        // Takes the graph out of the map, so a failed update never leaves a half-updated one.
        let usable = self.transition_graphs.remove(&graph_key).and_then(|mut built| {
            let changed = built.applied != *params;
            let prefixes: &[&str] = if built.matted { &["transition.", "mattes."] } else { &[""] };
            let updated = prefixes.iter().try_for_each(|prefix| update_graph_params(&mut built.graph, prefix, package, &built.applied, params));
            match updated {
                Ok(()) if changed && needs_rebuild(&self.gpu, &built.graph, &pads) => None,
                Ok(()) => {
                    built.applied.clone_from(params);
                    Some(Ok(built))
                }
                Err(message) => Some(Err(message)),
            }
        });
        let mut built = match usable {
            Some(result) => result?,
            None => {
                let matted = see_through && {
                    // One trial per graph, halfway through, and none between two opaque pictures.
                    let mut trial = build_transition_graph(&self.gpu.context, &self.paths, package, params, false)?;
                    trial.set_param("progress", &[0.5]).map_err(|e| format!("package {package}: setting progress failed: {e}"))?;
                    writes_alpha(&self.gpu, &mut trial, 2, &info)
                };
                TransitionGraph { graph: build_transition_graph(&self.gpu.context, &self.paths, package, params, matted)?, matted, applied: params.clone(), last_used: 0 }
            }
        };
        let output = self.acquire()?;
        let mut inputs = [self.images[from.0].frame(), self.images[to.0].frame()];
        let result = transition_param_names(built.matted, "progress")
            .iter()
            .try_for_each(|name| built.graph.set_param(name, &[value]))
            .map_err(|e| format!("package {package}: setting progress failed: {e}"))
            .and_then(|()| Self::run_graph(&self.gpu, &mut built.graph, &mut inputs, &mut self.images, output, &info));
        built.last_used = self.frames;
        self.transition_graphs.insert(graph_key, built);
        if let Err(e) = result {
            self.release_image(output);
            return Err(RenderError(e));
        }
        self.images[from.0].fence_value = inputs[0].fence_value;
        self.images[to.0].fence_value = inputs[1].fence_value;
        // Both sides are read as they are, premultiplied or opaque, so what they mix to is premultiplied.
        self.images[output.0].premultiplied = see_through;
        self.checked_output(output)
    }

    fn composite_impl(&mut self, base: ImageId, top: ImageId, at: FrameContext) -> Result<ImageId, RenderError> {
        let info = Self::info(at);
        let output = self.acquire()?;
        // The base is what stands behind, taken as it is. Only the top is mixed through its alpha, so
        // only its premultiplied colours have to be turned back for the overlay.
        let mut inputs = [self.images[base.0].frame(), self.images[top.0].composited_top()];
        let result = Self::run_graph(&self.gpu, &mut self.overlay, &mut inputs, &mut self.images, output, &info);
        if let Err(e) = result {
            self.release_image(output);
            return Err(RenderError(e));
        }
        self.images[base.0].fence_value = inputs[0].fence_value;
        self.images[top.0].fence_value = inputs[1].fence_value;
        self.checked_output(output)
    }

    fn blank_impl(&mut self) -> Result<ImageId, RenderError> {
        Ok(BLANK_IMAGE)
    }

    fn read_impl(&mut self, image: ImageId, rgba: &mut Vec<u8>) -> Result<(), RenderError> {
        let (width, height) = (self.width as usize, self.height as usize);
        if image == BLANK_IMAGE {
            rgba.clear();
            rgba.resize(width * height * 4, 0);
            rgba.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);
            return Ok(());
        }
        let gpu = self.gpu.clone();
        let source = &self.images[image.0];
        source.wait()?;
        let buffer = self.readback.get_or_insert_with(|| readback_buffer(&gpu, source.width, source.height));
        source.read_rgba(&gpu, buffer, rgba)?;
        gpu.check_errors()?;
        Ok(())
    }

    fn release_impl(&mut self, image: ImageId) {
        self.release_image(image);
    }

    fn end_frame_impl(&mut self, used: &[ClipKey]) {
        for key in used {
            self.clip_graphs_used.insert(*key, self.frames);
        }
        self.frames += 1;
        let frames = self.frames;
        self.clip_graphs_used.retain(|_, seen| frames - *seen <= GRAPH_IDLE_FRAMES);
        let seen = &self.clip_graphs_used;
        self.clip_graphs.retain(|key| seen.contains_key(&key));
        self.matte_leads.retain(|key| seen.contains_key(&key));
        self.matte_neighbours.retain(|key, _| seen.contains_key(key));
        self.transition_graphs.retain(|_, built| frames - built.last_used <= GRAPH_IDLE_FRAMES);
        self.forget_transparent(|used| frames - used > IMAGE_IDLE_FRAMES);
        self.images.end_frame(IMAGE_IDLE_FRAMES, Image::idle);
    }

    fn trim_impl(&mut self) {
        self.forget_transparent(|_| true);
        self.images.trim(Image::idle);
        self.spares.clear();
        self.matte_neighbours.clear();
        self.matte_cache.clear();
        self.matte_windows.clear();
        self.gpu.context.trim_pool();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    use std::sync::Barrier;
    use std::time::Instant;

    /// Review 5: on a layer canvas larger than the output, a parameter in pixels (its value, or its
    /// default when not set) grows with the canvas within its bounds; others stay.
    #[test]
    fn parameters_in_pixels_grow_with_the_canvas() {
        let manifest: gpufx_core::Manifest = serde_json::from_value(json!({
            "api": 1, "id": "t", "name": "t", "used_for": ["gpufx"], "version": "1.0.0", "inputs": [{ "name": "src" }],
            "params": [
                { "name": "radius", "type": "int", "default": 2, "min": 0, "max": 64, "description": "Horizontal radius in pixels" },
                { "name": "sigma", "type": "float", "default": 1.0, "min": 0.0, "max": 10.0, "description": "Sigma, in pixels" },
                { "name": "strength", "type": "float", "default": 1.0, "description": "How much a pixel changes" },
                { "name": "on", "type": "bool", "default": true, "description": "Whether pixels change" }
            ],
            "groups": [{ "passes": [{ "shader": "a.wgsl", "inputs": ["src"], "outputs": ["out"] }] }]
        }))
        .expect("a manifest");
        let pixels = pixel_params_of(&manifest);
        assert_eq!(pixels.iter().map(|param| param.name.as_str()).collect::<Vec<_>>(), ["radius", "sigma"], "numbers said to be in pixels");
        let mut params = serde_json::from_value::<Map<String, Value>>(json!({ "radius": 5, "strength": 2.0 })).expect("params");
        scale_pixel_params(&mut params, &pixels, 1.5);
        assert_eq!(params["radius"], json!(8), "rounded");
        assert_eq!(params["sigma"], json!(1.5), "the default scaled");
        assert_eq!(params["strength"], json!(2.0), "not in pixels");
        let mut params = serde_json::from_value::<Map<String, Value>>(json!({ "radius": 60, "sigma": 9.0 })).expect("params");
        scale_pixel_params(&mut params, &pixels, 2.0);
        assert_eq!((params["radius"].clone(), params["sigma"].clone()), (json!(64), json!(10.0)), "kept within the bounds");
    }

    fn params(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// The hardware device and the overlay graph, or `None` when the machine has no such device.
    fn overlay_on_hardware() -> Option<(Gpu, EffectGraph)> {
        let Some(gpu) = Gpu::create_hardware().expect("device") else {
            assert!(std::env::var_os("GPUFX_REQUIRE_GPU").is_none(), "GPUFX_REQUIRE_GPU is set, but there is no hardware adapter");
            return None;
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let overlay = load_overlay(&gpu.context, &ProjectPaths::new(Path::new("project.json"), vec![root])).expect("the overlay package");
        Some((gpu, overlay))
    }

    #[test]
    fn the_rebuild_check_waits_for_the_submit_gate() {
        const HELD: Duration = Duration::from_millis(200);
        let Some((gpu, overlay)) = overlay_on_hardware() else { return };
        let taken = Barrier::new(2);
        let waited = std::thread::scope(|scope| {
            scope.spawn(|| {
                let _gate = gpu.lock_submits();
                taken.wait();
                std::thread::sleep(HELD);
            });
            taken.wait();
            let started = Instant::now();
            needs_rebuild(&gpu, &overlay, &[(16, 16), (16, 16)]);
            started.elapsed()
        });
        assert!(waited >= HELD / 2, "the check ran while the gate was held, after {waited:?}");
    }

    #[test]
    fn a_huge_blur_clamps_to_the_same_fraction_of_every_frame_height() {
        for height in [540_u32, 1080, 2160] {
            let fraction = blur_pixels(10.0, height) / f64::from(height);
            assert!((fraction - MAX_BLUR_FRACTION).abs() < 1e-12, "{height}: {fraction}");
        }
        assert!(blur_pixels(10.0, 2160) <= 48.0 + 1e-9);
        assert_eq!(blur_pixels(0.01, 1000), 10.0, "a small blur is not clamped");
    }

    #[test]
    fn a_failing_output_size_ends_the_step_before_gpufx_runs() {
        let Some((gpu, mut overlay)) = overlay_on_hardware() else { return };
        let mut images = ImageSlots::default();
        images.push(Image::create(&gpu, 16, 16).expect("an image"));
        // The overlay takes two inputs, so asking for its size with one fails.
        let mut inputs = [images[0].frame()];
        let error = D3d12Compositor::run_graph(&gpu, &mut overlay, &mut inputs, &mut images, ImageId(0), &FrameInfo::new(0.0, 0)).expect_err("one input is refused");
        assert!(error.starts_with("computing the output size failed"), "{error}");
    }

    #[test]
    fn a_blurred_pose_softens_an_edge_and_no_blur_keeps_it_sharp() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let (width, height) = (640u32, 360u32);
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), width, height).expect("a compositor");
        // White on the left half, black on the right.
        let rgba = (0..width * height).flat_map(|i| if i % width < width / 2 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }).collect();
        let picture = StillPicture { width, height, rgba, has_alpha: false };
        let mut draw = |blur: f64| {
            let image = ImageId(compositor.images.push(Image::upload(&compositor.gpu, &picture).expect("an upload")));
            let transform = ClipTransform { blur, ..ClipTransform::default() };
            let placed = compositor.place(image, transform, f64::from(width) / f64::from(height), (0.0, 0.0), false, &FrameInfo::new(0.0, 0)).expect("placed");
            let mut rgba = Vec::new();
            compositor.read(placed, &mut rgba).expect("read");
            compositor.release(placed);
            let at = |x: u32| rgba[((height / 2 * width + x) * 4) as usize];
            (at(width / 2 - 1), at(width / 2))
        };
        assert_eq!(draw(0.0), (255, 0), "no blur leaves the edge as it is");
        let (left, right) = draw(MAX_BLUR_FRACTION);
        assert!(left < 250 && right > 5, "the largest blur, 8 pixels at this height, mixes both sides of the edge: {left} {right}");
    }

    #[test]
    fn a_corner_pinned_picture_lands_on_its_corners_in_perspective() {
        let Some(mut compositor) = censor_rig() else { return };
        let (width, height) = (compositor.width, compositor.height);
        // A checker of 8 x 8 cells, white and black, each cell's colour known from its parity.
        let rgba = (0..width * height).flat_map(|i| {
            let (x, y) = (i % width, i / width);
            if (x * 8 / width + y * 8 / height) % 2 == 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }
        }).collect();
        let picture = StillPicture { width, height, rgba, has_alpha: false };
        let corners = [[0.2, 0.2], [0.7, 0.1], [0.8, 0.9], [0.3, 0.7]];
        let unit = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let pin = engine::tracker::homography::Homography::from_quads(&unit, &corners).unwrap();
        let image = ImageId(compositor.images.push(Image::upload(&compositor.gpu, &picture).expect("an upload")));
        let transform = ClipTransform { pin: Some(pin), ..ClipTransform::default() };
        let placed = compositor.place(image, transform, f64::from(width) / f64::from(height), (0.0, 0.0), false, &FrameInfo::new(0.0, 0)).expect("placed");
        let mut rgba = Vec::new();
        compositor.read(placed, &mut rgba).expect("read");
        compositor.release(placed);
        let pixel = |point: [f64; 2]| {
            let (x, y) = ((point[0] * f64::from(width)) as u32, (point[1] * f64::from(height)) as u32);
            let at = ((y * width + x) * 4) as usize;
            [rgba[at], rgba[at + 3]]
        };
        // Every cell's middle, taken through the homography, shows that cell's colour: an affine
        // (two triangle) warp would put the inner cells off by more than half a cell here.
        for j in 0..8 {
            for i in 0..8 {
                let middle = pin.apply([(f64::from(i) + 0.5) / 8.0, (f64::from(j) + 0.5) / 8.0]).unwrap();
                let wanted = if (i + j) % 2 == 0 { 255 } else { 0 };
                assert_eq!(pixel(middle), [wanted, 255], "cell {i}, {j} at {middle:?}");
            }
        }
        // Outside the quad the frame stays transparent.
        for outside in [[0.05, 0.05], [0.95, 0.5], [0.5, 0.95], [0.1, 0.9]] {
            assert_eq!(pixel(outside)[1], 0, "{outside:?}");
        }
    }

    /// A compositor of 640x360 on hardware, or `None` without one.
    fn censor_rig() -> Option<D3d12Compositor> {
        let (gpu, _) = overlay_on_hardware()?;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        Some(D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 640, 360).expect("a compositor"))
    }

    /// Hides `region` of a picture whose pixel (x, y) is `paint(x, y)`, and reads the result.
    fn hidden(compositor: &mut D3d12Compositor, paint: impl Fn(u32, u32) -> [u8; 4], region: CensorRegion) -> Vec<u8> {
        hidden_stretched(compositor, paint, region, 1.0)
    }

    /// [`hidden`] for a picture stretched over the frame by `stretch` (see [`picture_stretch`]).
    fn hidden_stretched(compositor: &mut D3d12Compositor, paint: impl Fn(u32, u32) -> [u8; 4], region: CensorRegion, stretch: f64) -> Vec<u8> {
        let (width, height) = (compositor.width, compositor.height);
        let rgba = (0..width * height).flat_map(|i| paint(i % width, i / width)).collect();
        let picture = StillPicture { width, height, rgba, has_alpha: false };
        let image = ImageId(compositor.images.push(Image::upload(&compositor.gpu, &picture).expect("an upload")));
        let output = compositor.hide(image, &region, stretch, &FrameInfo::new(0.0, 0)).expect("hidden");
        let mut rgba = Vec::new();
        compositor.read(output, &mut rgba).expect("read");
        compositor.release(output);
        compositor.release(image);
        rgba
    }

    /// The middle half of the frame, upright and sharp.
    fn middle_region(mode: CensorMode) -> CensorRegion {
        CensorRegion { rect: PlacedRect { x: 0.25, y: 0.25, width: 0.5, height: 0.5 }, rotation: 0.0, shape: RegionShape::Rect, points: Vec::new(), feather: 0.0, mode, opacity: 1.0, quad: None }
    }

    fn red(rgba: &[u8], x: u32, y: u32) -> u8 {
        rgba[((y * 640 + x) * 4) as usize]
    }

    fn stripes(x: u32, _y: u32) -> [u8; 4] {
        if x % 2 == 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }
    }

    #[test]
    fn a_pixelated_region_is_blocks_inside_and_the_picture_outside() {
        let Some(mut compositor) = censor_rig() else { return };
        // 48 pixels of a 1080-line frame are 16 at 360 lines.
        let rgba = hidden(&mut compositor, stripes, middle_region(CensorMode::Pixelate { block: 48.0 }));
        for x in 160..176 {
            assert_eq!(red(&rgba, x, 176), red(&rgba, 160, 176), "one block, one colour, at x {x}");
        }
        let inside = red(&rgba, 170, 180);
        assert!((100..=155).contains(&inside), "the mean of the stripes: {inside}");
        for x in 0..8 {
            assert_eq!(red(&rgba, x, 180), stripes(x, 180)[0], "outside, the stripes as they were");
            assert_eq!(red(&rgba, 320 + x, 40), stripes(320 + x, 40)[0], "above the region too");
        }
    }

    #[test]
    fn a_blurred_region_softens_an_edge_only_inside() {
        let Some(mut compositor) = censor_rig() else { return };
        let edge = |x: u32, _y: u32| if x < 320 { [255, 255, 255, 255] } else { [0, 0, 0, 255] };
        let rgba = hidden(&mut compositor, edge, middle_region(CensorMode::Blur { radius: 60.0 }));
        let (left, right) = (red(&rgba, 319, 180), red(&rgba, 320, 180));
        assert!(left < 230 && right > 25, "the edge is mixed inside: {left} {right}");
        assert_eq!((red(&rgba, 319, 20), red(&rgba, 320, 20)), (255, 0), "and sharp above the region");
    }

    #[test]
    fn a_feathered_edge_goes_smoothly_and_an_ellipse_leaves_its_corners() {
        let Some(mut compositor) = censor_rig() else { return };
        let white = |_x: u32, _y: u32| [255, 255, 255, 255];
        let black = CensorMode::Solid { color: [0, 0, 0, 255] };
        let rgba = hidden(&mut compositor, white, CensorRegion { feather: 1.0, ..middle_region(black) });
        let row: Vec<u8> = (160..=320).step_by(8).map(|x| red(&rgba, x, 180)).collect();
        assert!(row.windows(2).all(|pair| pair[1] <= pair[0]), "darker toward the middle: {row:?}");
        assert!(row[0] > 240 && *row.last().unwrap() < 15, "{row:?}");
        assert!(row.iter().filter(|value| (40..=215).contains(*value)).count() >= 4, "with steps between: {row:?}");

        let rgba = hidden(&mut compositor, white, CensorRegion { shape: RegionShape::Ellipse, ..middle_region(black) });
        assert_eq!(red(&rgba, 320, 180), 0, "the middle is hidden");
        assert_eq!(red(&rgba, 165, 95), 255, "a corner of the box is outside the ellipse");
        assert_eq!(red(&rgba, 175, 180), 0, "the left of the ellipse is inside");
    }

    #[test]
    fn a_polygon_region_hides_inside_its_points_by_the_even_odd_rule() {
        let Some(mut compositor) = censor_rig() else { return };
        let white = |_x: u32, _y: u32| [255, 255, 255, 255];
        let black = CensorMode::Solid { color: [0, 0, 0, 255] };
        // A triangle over the box (pixels 160..480 by 90..270): top-left, top-right, bottom-left.
        let triangle = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let rgba = hidden(&mut compositor, white, CensorRegion { shape: RegionShape::Polygon, points: triangle.clone(), ..middle_region(black) });
        assert_eq!(red(&rgba, 200, 120), 0, "near the corner of the right angle is inside");
        assert_eq!(red(&rgba, 440, 240), 255, "the far corner of the box is outside the triangle");
        assert_eq!(red(&rgba, 100, 120), 255, "outside the box");

        // A pentagram: its middle is covered twice, so it stays.
        let star: Vec<[f64; 2]> = (0..5).map(|i| {
            let a = std::f64::consts::TAU * f64::from(i * 2) / 5.0 - std::f64::consts::FRAC_PI_2;
            [0.5 + 0.5 * a.cos(), 0.5 + 0.5 * a.sin()]
        }).collect();
        let rgba = hidden(&mut compositor, white, CensorRegion { shape: RegionShape::Polygon, points: star, ..middle_region(black) });
        assert_eq!(red(&rgba, 320, 180), 255, "the middle of a pentagram is outside");
        assert_eq!(red(&rgba, 320, 100), 0, "its top point is inside");

        // A soft edge darkens toward the inside, measured to the nearest side.
        let rgba = hidden(&mut compositor, white, CensorRegion { shape: RegionShape::Polygon, points: triangle, feather: 1.0, ..middle_region(black) });
        let row: Vec<u8> = (160..=240).step_by(8).map(|x| red(&rgba, x, 120)).collect();
        assert!(row[0] > 200 && row.windows(2).all(|pair| pair[1] <= pair[0]), "darker away from the left side: {row:?}");
    }

    #[test]
    fn a_thin_polygon_with_a_full_soft_edge_still_hides_its_middle() {
        let Some(mut compositor) = censor_rig() else { return };
        let white = |_x: u32, _y: u32| [255, 255, 255, 255];
        // A strip 18 pixels high across the box (pixels 160..480 by 90..270).
        let strip = vec![[0.0, 0.45], [1.0, 0.45], [1.0, 0.55], [0.0, 0.55]];
        let rgba = hidden(&mut compositor, white, CensorRegion { shape: RegionShape::Polygon, points: strip, feather: 1.0, ..middle_region(CensorMode::Solid { color: [0, 0, 0, 255] }) });
        assert!(red(&rgba, 320, 180) < 8, "the middle of the strip is hidden in full: {}", red(&rgba, 320, 180));
        assert_eq!(red(&rgba, 320, 120), 255, "outside the strip");
    }

    #[test]
    fn a_polygon_on_one_line_hides_nothing_not_its_box() {
        let Some(mut compositor) = censor_rig() else { return };
        let white = |_x: u32, _y: u32| [255, 255, 255, 255];
        let line = vec![[0.1, 0.1], [0.5, 0.5], [0.9, 0.9]];
        let rgba = hidden(&mut compositor, white, CensorRegion { shape: RegionShape::Polygon, points: line, ..middle_region(CensorMode::Solid { color: [0, 0, 0, 255] }) });
        assert_eq!(red(&rgba, 320, 180), 255, "the box stays as it was");
        assert_eq!(red(&rgba, 200, 120), 255);
    }

    #[test]
    fn points_row_keeps_sixteen_bits_a_coordinate() {
        let row = crate::censor_mix::points_row(&[[0.0, 1.0], [0.5, 0.25]]);
        assert_eq!(row.len(), 256 * 4);
        assert_eq!(&row[..8], &[0, 0, 255, 255, 128, 0, 64, 0]);
        assert!(row[8..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_turned_region_and_a_region_over_nothing() {
        let Some(mut compositor) = censor_rig() else { return };
        let white = |_x: u32, _y: u32| [255, 255, 255, 255];
        let square = CensorRegion { rect: PlacedRect { x: 0.4, y: 0.3, width: 0.225, height: 0.4 }, ..middle_region(CensorMode::Solid { color: [0, 0, 0, 255] }) };
        // A square of 144 pixels turned 45 degrees: its upright corner is outside, its middle inside.
        let rgba = hidden(&mut compositor, white, CensorRegion { rotation: 45.0, ..square });
        let left = (square.rect.x * 640.0) as u32 + 3;
        let top = (square.rect.y * 360.0) as u32 + 3;
        assert_eq!(red(&rgba, left, top), 255, "the upright corner is outside the turned square");
        assert_eq!(red(&rgba, left + 69, top + 69), 0);

        let output = compositor.hide(BLANK_IMAGE, &middle_region(CensorMode::Solid { color: [255, 0, 0, 255] }), 1.0, &FrameInfo::new(0.0, 0)).expect("hidden");
        let mut rgba = Vec::new();
        compositor.read(output, &mut rgba).expect("read");
        compositor.release(output);
        assert_eq!(&rgba[((180 * 640 + 320) * 4) as usize..][..3], [255, 0, 0], "a box of colour over nothing");
        assert_eq!(&rgba[..3], [0, 0, 0], "black around it");
        assert!(matches!(compositor.hide(BLANK_IMAGE, &middle_region(CensorMode::Blur { radius: 10.0 }), 1.0, &FrameInfo::new(0.0, 0)), Ok(BLANK_IMAGE)));
    }

    /// Lays a red picture of the whole frame out by `layout` (for a source of `source_aspect`) and
    /// reads the result.
    fn laid_out(compositor: &mut D3d12Compositor, layout: engine::layer_render::PictureLayout, source_aspect: f64, opacity: f64) -> Vec<u8> {
        let (width, height) = (compositor.width, compositor.height);
        let rgba = (0..width * height).flat_map(|_| [255, 0, 0, 255]).collect();
        let picture = StillPicture { width, height, rgba, has_alpha: false };
        let image = ImageId(compositor.images.push(Image::upload(&compositor.gpu, &picture).expect("an upload")));
        let transform = ClipTransform { layout: Some(layout), opacity, ..ClipTransform::default() };
        let output = compositor.place_sharp(image, transform, source_aspect, (0.0, 0.0), false, &FrameInfo::new(0.0, 0)).expect("laid out");
        let mut rgba = Vec::new();
        compositor.read(output, &mut rgba).expect("read");
        compositor.release(output);
        rgba
    }

    /// A stabilized picture is moved inside its own space before it is placed, on both ways of
    /// placing it: the layout of the layer model and the plain placement.
    #[test]
    fn a_stabilized_picture_moves_inside_its_own_frame() {
        use engine::layer::{ContentCrop, ContentFit};
        use engine::layer_render::{ContentPlacement, PictureLayout};
        let Some(mut compositor) = censor_rig() else { return };
        let alpha = |rgba: &[u8], x: u32, y: u32| rgba[((y * 640 + x) * 4 + 3) as usize];
        // A quarter of the picture to the right: its left quarter shows nothing.
        let warp = engine::PictureWarp { m: [1.0, 0.0, 0.25, 0.0, 1.0, 0.0] };
        let content = ContentPlacement { fit: ContentFit::Stretch, pan: [0.5, 0.5], zoom: 1.0, rotation: 0.0, crop: ContentCrop::default(), frame: [640.0, 360.0] };
        let place = |compositor: &mut D3d12Compositor, transform: ClipTransform| {
            let rgba = (0..640 * 360).flat_map(|_| [255, 0, 0, 255]).collect();
            let picture = StillPicture { width: 640, height: 360, rgba, has_alpha: false };
            let image = ImageId(compositor.images.push(Image::upload(&compositor.gpu, &picture).expect("an upload")));
            let output = compositor.place_sharp(image, transform, 640.0 / 360.0, (0.0, 0.0), false, &FrameInfo::new(0.0, 0)).expect("placed");
            let mut rgba = Vec::new();
            compositor.read(output, &mut rgba).expect("read");
            compositor.release(output);
            rgba
        };
        for transform in [ClipTransform { layout: Some(PictureLayout::Content(content)), stabilize: Some(warp), ..ClipTransform::default() }, ClipTransform { stabilize: Some(warp), ..ClipTransform::default() }] {
            let rgba = place(&mut compositor, transform);
            assert_eq!(alpha(&rgba, 100, 180), 0, "{transform:?}: the edge the move reveals");
            assert_eq!((red(&rgba, 200, 180), alpha(&rgba, 200, 180)), (255, 255), "{transform:?}: the moved picture");
            assert_eq!(alpha(&rgba, 630, 180), 255, "{transform:?}: the picture past its right edge is cut by the frame");
        }
    }

    /// Layer model: the basic layouts on the GPU, read back at a few pixels (golden points).
    #[test]
    fn a_layer_layout_draws_the_frame_and_the_fitted_content_where_the_math_says() {
        use engine::layer::{ContentCrop, ContentFit};
        use engine::layer_render::{ContentPlacement, PictureLayout, UNIT_CORNERS};
        let Some(mut compositor) = censor_rig() else { return };
        let alpha = |rgba: &[u8], x: u32, y: u32| rgba[((y * 640 + x) * 4 + 3) as usize];
        // The fast path: the whole frame, opaque, is the picture itself.
        let rgba = laid_out(&mut compositor, PictureLayout::Quad(UNIT_CORNERS), 640.0 / 360.0, 1.0);
        assert_eq!((red(&rgba, 0, 0), red(&rgba, 639, 359)), (255, 255));
        // A frame of the left half: red there, transparent on the right.
        let left = [[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [0.0, 1.0]];
        let rgba = laid_out(&mut compositor, PictureLayout::Quad(left), 640.0 / 360.0, 1.0);
        assert_eq!((red(&rgba, 100, 180), alpha(&rgba, 100, 180)), (255, 255));
        assert_eq!(alpha(&rgba, 500, 180), 0, "outside the frame");
        // A square source contained in the 640x360 frame: 360 px wide in the middle (140..500).
        let content = ContentPlacement { fit: ContentFit::Contain, pan: [0.5, 0.5], zoom: 1.0, rotation: 0.0, crop: ContentCrop::default(), frame: [640.0, 360.0] };
        let rgba = laid_out(&mut compositor, PictureLayout::Content(content), 1.0, 1.0);
        assert_eq!(alpha(&rgba, 145, 180), 255);
        assert_eq!(alpha(&rgba, 495, 180), 255);
        assert_eq!(alpha(&rgba, 130, 180), 0, "left of the contained box");
        assert_eq!(alpha(&rgba, 510, 180), 0, "right of it");
        // Covered, it fills the frame; at half opacity it is half red.
        let rgba = laid_out(&mut compositor, PictureLayout::Content(ContentPlacement { fit: ContentFit::Cover, ..content }), 1.0, 0.5);
        assert!((120..=135).contains(&alpha(&rgba, 10, 10)), "{}", alpha(&rgba, 10, 10));
        // A crop of the left half of a source of the frame's shape, stretched: the whole frame.
        let cropped = ContentPlacement { fit: ContentFit::Stretch, crop: ContentCrop { left: 0.0, top: 0.0, right: 0.5, bottom: 1.0 }, ..content };
        let rgba = laid_out(&mut compositor, PictureLayout::Content(cropped), 640.0 / 360.0, 1.0);
        assert_eq!((alpha(&rgba, 5, 5), alpha(&rgba, 634, 354)), (255, 255));
    }

    #[test]
    fn a_video_locked_in_perspective_draws_the_planar_surface_back_where_it_stood() {
        let Some(mut compositor) = censor_rig() else { return };
        let (width, height) = (compositor.width, compositor.height);
        let aspect = f64::from(width) / f64::from(height);
        let mut project = engine::Project::from_flat_json(r#"{"version":1,"output":{"width":640,"height":360,"frame_rate":{"num":30,"den":1}},"tracks":[
            {"clips":[{"source":"a.mp4","start":0,"source_in":0,"duration":180000,"lock":{"track_id":7,"anchor_source_time":0,"perspective":true}}]}]}"#).expect("a project");
        let planar = |seconds: f64, quad| engine::TrackSample::from_quad(engine::Time::from_ticks((seconds * 90_000.0) as i64), quad, aspect, 1.0, false);
        let first = [[0.2, 0.3], [0.45, 0.3], [0.45, 0.7], [0.2, 0.7]];
        let later = [[0.5, 0.2], [0.85, 0.3], [0.8, 0.65], [0.55, 0.8]];
        project.motion_tracks.push(engine::MotionTrack { kind: Default::default(), id: 7, media_path: "a.mp4".into(), aspect, samples: vec![planar(0.0, first), planar(2.0, later)] });
        let layers = engine::layers_at_frame(&project, 30);
        let engine::LayerContent::Clip(sample) = layers[0].content else { panic!("one clip") };
        let transform = sample.transform;
        assert!(transform.pin.is_some(), "the lock pins the clip");
        let mapping = project.clip_frame_mapping(0, 0, engine::Time::from_ticks(90_000), aspect).expect("a mapping");
        // A checker of 16 x 9 cells.
        let cell = |x: f64, y: f64| ((x * 16.0) as u32 + (y * 9.0) as u32) % 2 == 0;
        let rgba = (0..width * height).flat_map(|i| if cell(f64::from(i % width) / f64::from(width), f64::from(i / width) / f64::from(height)) { [255, 255, 255, 255] } else { [0, 0, 0, 255] }).collect();
        let picture = StillPicture { width, height, rgba, has_alpha: false };
        let image = ImageId(compositor.images.push(Image::upload(&compositor.gpu, &picture).expect("an upload")));
        let placed = compositor.place(image, transform, aspect, (0.0, 0.0), false, &FrameInfo::new(0.0, 0)).expect("placed");
        let mut rgba = Vec::new();
        compositor.read(placed, &mut rgba).expect("read");
        compositor.release(placed);
        // The object now (half way) shows on screen at the corners it had at the anchor: each cell
        // middle inside it lands where the mapping, pin included, says, with its own colour.
        let now = project.motion_tracks[0].quad_at(engine::Time::from_ticks(90_000), 0.0).unwrap();
        let anchor_middle = mapping.to_frame([(now[0][0] + now[2][0]) / 2.0, (now[0][1] + now[2][1]) / 2.0]);
        assert!((anchor_middle[0] - 0.325).abs() < 0.06 && (anchor_middle[1] - 0.5).abs() < 0.06, "near the anchor's middle: {anchor_middle:?}");
        let mut checked = 0;
        for j in 0..9 {
            for i in 0..16 {
                let point = [(f64::from(i) + 0.5) / 16.0, (f64::from(j) + 0.5) / 9.0];
                if !engine::tracker::homography::quad_contains(&now, point, 0.0) {
                    continue;
                }
                let screen = mapping.to_frame(point);
                let (x, y) = ((screen[0] * f64::from(width)) as u32, (screen[1] * f64::from(height)) as u32);
                let wanted = if cell(point[0], point[1]) { 255 } else { 0 };
                assert_eq!(rgba[((y * width + x) * 4) as usize], wanted, "cell {i}, {j} at {screen:?}");
                checked += 1;
            }
        }
        assert!(checked >= 6, "{checked} cells checked");
    }

    #[test]
    fn a_region_in_perspective_hides_its_quadrilateral_not_its_bounding_box() {
        let Some(mut compositor) = censor_rig() else { return };
        let white = |_x: u32, _y: u32| [255, 255, 255, 255];
        let quad = [[0.3, 0.2], [0.7, 0.35], [0.7, 0.65], [0.3, 0.8]];
        let at = |x: f64, y: f64| ((x * 640.0) as u32, (y * 360.0) as u32);
        let rgba = hidden(&mut compositor, white, CensorRegion { quad: Some(quad), ..middle_region(CensorMode::Solid { color: [0, 0, 0, 255] }) });
        let (x, y) = at(0.5, 0.5);
        assert_eq!(red(&rgba, x, y), 0, "the middle of the quadrilateral is hidden");
        let (x, y) = at(0.33, 0.25);
        assert_eq!(red(&rgba, x, y), 0, "inside near the tall side");
        // Inside the bounding box and inside the rectangle the region's rect would give, but above
        // the slanted top side.
        let (x, y) = at(0.68, 0.25);
        assert_eq!(red(&rgba, x, y), 255, "above the slanted side");
        let (x, y) = at(0.68, 0.75);
        assert_eq!(red(&rgba, x, y), 255, "below the slanted side");
        // The ellipse in perspective leaves the corners of the quadrilateral.
        let rgba = hidden(&mut compositor, white, CensorRegion { quad: Some(quad), shape: RegionShape::Ellipse, ..middle_region(CensorMode::Solid { color: [0, 0, 0, 255] }) });
        let (x, y) = at(0.32, 0.25);
        assert_eq!(red(&rgba, x, y), 255, "a corner is outside the ellipse");
        let (x, y) = at(0.5, 0.5);
        assert_eq!(red(&rgba, x, y), 0);
        // On the picture of an effect region with a margin, the corners move with the margin.
        let (regions, _) = picture_regions(vec![CensorRegion { quad: Some(quad), ..middle_region(CensorMode::Solid { color: [0, 0, 0, 255] }) }], 16.0 / 9.0, (0.25, 0.0), 640, 360);
        assert_eq!(regions[0].quad.unwrap()[0], [(0.3 + 0.25) / 1.5, 0.2]);
    }

    #[test]
    fn a_turned_ellipse_on_a_tall_picture_keeps_its_shape_on_the_picture() {
        let Some(mut compositor) = censor_rig() else { return };
        // A 9:16 picture stretched over the 16:9 frame; a circle on it (0.4 of its width, as tall),
        // turned 45 degrees, stays a circle on the picture: on the frame, an upright ellipse 256
        // pixels wide and 81 tall around the middle.
        let aspect = 9.0 / 16.0;
        let (regions, stretch) = picture_regions(vec![CensorRegion { rect: PlacedRect { x: 0.3, y: 0.5 - 0.4 * aspect / 2.0, width: 0.4, height: 0.4 * aspect }, rotation: 45.0, shape: RegionShape::Ellipse, ..middle_region(CensorMode::Solid { color: [0, 0, 0, 255] }) }], aspect, (0.0, 0.0), 640, 360);
        let white = |_x: u32, _y: u32| [255, 255, 255, 255];
        let rgba = hidden_stretched(&mut compositor, white, regions[0].clone(), stretch);
        assert_eq!(red(&rgba, 320 + 115, 180), 0, "far along the width is inside");
        assert_eq!(red(&rgba, 320 - 115, 180), 0);
        assert_eq!(red(&rgba, 320, 180 + 35), 0, "near the top and bottom too");
        assert_eq!(red(&rgba, 320, 180 + 46), 255, "past the height is outside");
        assert_eq!((red(&rgba, 320 + 70, 180 + 70), red(&rgba, 320 + 70, 180 - 70)), (255, 255), "and the diagonals, one of which an ellipse turned on the frame would cover");
    }

    #[test]
    fn a_margin_and_the_picture_shape_map_a_region_onto_the_whole_picture() {
        let region = middle_region(CensorMode::Pixelate { block: 8.0 });
        let (regions, stretch) = picture_regions(vec![region.clone()], 2.0, (0.25, 0.0), 640, 360);
        let rect = regions[0].rect;
        assert!((rect.x - 0.5 / 1.5).abs() < 1e-9 && (rect.width - 0.5 / 1.5).abs() < 1e-9 && rect.y == 0.25, "{rect:?}");
        assert!((stretch - 3.0 * 360.0 / 640.0).abs() < 1e-9, "the whole picture is 3:1: {stretch}");
        assert_eq!(picture_regions(vec![region.clone()], 16.0 / 9.0, (0.0, 0.0), 640, 360).0[0], region);
    }

    #[test]
    fn the_blocks_of_a_pixelated_region_start_at_its_middle() {
        let Some(mut compositor) = censor_rig() else { return };
        // Blocks of 16 pixels; the middle of the region is at x 325, off the grid of the frame.
        let ramp = |x: u32, _y: u32| [((x / 2) % 256) as u8, 0, 0, 255];
        let region = CensorRegion { rect: PlacedRect { x: 0.25 + 5.0 / 640.0, ..middle_region(CensorMode::Pixelate { block: 48.0 }).rect }, ..middle_region(CensorMode::Pixelate { block: 48.0 }) };
        let rgba = hidden(&mut compositor, ramp, region);
        for x in 325..341 {
            assert_eq!(red(&rgba, x, 180), red(&rgba, 325, 180), "one block from the middle, at x {x}");
        }
        assert_ne!(red(&rgba, 324, 180), red(&rgba, 325, 180), "a new block starts at the middle");
    }

    /// Acquires `count` images at once, gives them back and ends the frame.
    fn busy_frame(slots: &mut ImageSlots<u32>, count: usize, created: &Cell<u32>) {
        let taken: Vec<usize> = (0..count)
            .map(|_| {
                slots
                    .acquire(|| {
                        created.set(created.get() + 1);
                        Ok::<_, ()>(created.get())
                    })
                    .unwrap()
            })
            .collect();
        for index in taken {
            slots.release(index);
        }
        slots.end_frame(IMAGE_IDLE_FRAMES, |_| true);
    }

    #[test]
    fn the_image_pool_shrinks_after_a_peak_and_steady_frames_create_nothing() {
        let mut slots = ImageSlots::default();
        let created = Cell::new(0);
        let held = slots.push(0);
        for _ in 0..10 {
            busy_frame(&mut slots, 2, &created);
        }
        assert_eq!(created.get(), 2, "steady frames reuse their images");
        busy_frame(&mut slots, 5, &created);
        assert_eq!((created.get(), slots.live()), (5, 6));
        for _ in 1..IMAGE_IDLE_FRAMES {
            busy_frame(&mut slots, 2, &created);
        }
        assert_eq!(slots.live(), 6, "the peak stays for the whole window");
        busy_frame(&mut slots, 2, &created);
        assert_eq!((created.get(), slots.live()), (5, 3), "the peak's extra images went, the steady two and the held one stay");
        assert_eq!(slots[held], 0, "an image in use keeps its index and is never freed");
        busy_frame(&mut slots, 4, &created);
        assert_eq!((created.get(), slots.live()), (7, 5), "a new peak fills empty slots");
        assert!(slots.slots.len() <= 6, "empty slots are reused before the list grows");
    }

    #[test]
    fn trimming_the_image_pool_keeps_what_the_gpu_still_uses() {
        let mut slots = ImageSlots::default();
        let busy = slots.acquire(|| Ok::<_, ()>(1)).unwrap();
        let done = slots.acquire(|| Ok::<_, ()>(2)).unwrap();
        let held = slots.acquire(|| Ok::<_, ()>(3)).unwrap();
        slots.release(busy);
        slots.release(done);
        slots.trim(|image| *image != 1);
        assert_eq!(slots.live(), 2);
        assert_eq!((slots[busy], slots[held]), (1, 3));
        assert_eq!(slots.acquire(|| Ok::<_, ()>(9)).unwrap(), busy, "the kept idle image is handed out again");
    }

    #[test]
    fn unused_graphs_and_idle_images_are_let_go() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        if !root.join("packages/gpufx/ffmpeg/dissolve/manifest.json").exists() {
            eprintln!("skipping: the packages submodule is not checked out");
            return;
        }
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 64, 36).expect("a compositor");
        let key = ClipKey { track: 0, clip: 0 };
        let effects = [ProjectEffect { package: "packages/gpufx/ffmpeg/invert".to_owned(), params: Map::new(), keyframes: Default::default(), region: None }];
        let (context, paths) = (compositor.gpu.context.clone(), compositor.paths.clone());
        compositor
            .clip_graphs
            .get_or_build(key, &["invert".to_owned()][..], || build_clip_graph(&context, &paths, 64, 36, &effects, false, 0).map(|(graph, clocks)| ClipGraph { graph, applied: vec![Map::new()], clocks }))
            .expect("a clip graph");
        let (from, to) = (compositor.acquire().unwrap(), compositor.acquire().unwrap());
        let progress = Progress { elapsed: Time::from_ticks(1), total: Time::from_ticks(2) };
        let at = FrameContext { index: 0, time: Time::from_ticks(0) };
        let mixed = compositor.transition("packages/gpufx/ffmpeg/dissolve", &Map::new(), from, to, progress, at).expect("a transition");
        let mut rgba = Vec::new();
        compositor.read(mixed, &mut rgba).expect("read");
        for image in [from, to, mixed] {
            compositor.images[image.0].wait().unwrap();
            compositor.release(image);
        }
        compositor.end_frame(&[key]);
        assert_eq!((compositor.cached_graphs(), compositor.pool_images()), ((1, 1), 3));
        let other = ClipKey { track: 1, clip: 0 };
        for _ in 1..GRAPH_IDLE_FRAMES.min(IMAGE_IDLE_FRAMES) {
            compositor.end_frame(&[other]);
        }
        assert_eq!(compositor.cached_graphs(), (1, 1), "kept for the whole window");
        for _ in 0..GRAPH_IDLE_FRAMES.max(IMAGE_IDLE_FRAMES) - GRAPH_IDLE_FRAMES.min(IMAGE_IDLE_FRAMES) + 1 {
            compositor.end_frame(&[other]);
        }
        assert_eq!((compositor.cached_graphs(), compositor.pool_images()), ((0, 0), 0), "a removed clip's graph, an unused transition and idle images go");
        compositor.trim();
        assert_eq!(compositor.gpu.context.pool_stats().idle, 0, "trim empties the shared texture pool");
    }

    /// A transition that writes an alpha of one over two see-through pictures of different shapes
    /// must mix their alphas as it mixes their colours: halfway, a pixel solid on one side and empty
    /// on the other is half covered, not a solid darkened pixel (a black halo).
    #[test]
    fn a_transition_writing_solid_alpha_mixes_the_alphas_of_both_sides() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let root = std::env::temp_dir().join(format!("gpufx-transition-alpha-{}", std::process::id()));
        let package = root.join("packages/test/opaque-mix");
        std::fs::create_dir_all(package.join("shaders")).unwrap();
        let manifest = r#"{ "api": 1, "id": "test.opaque-mix", "name": "Opaque mix", "used_for": ["gpufx"], "version": "1.0.0",
            "inputs": [{ "name": "first" }, { "name": "second", "same_size": true }],
            "params": [{ "name": "progress", "type": "float", "default": 0, "min": 0, "max": 1 }],
            "groups": [{ "passes": [{ "shader": "shaders/main.wgsl" }] }] }"#;
        let shader = "@compute @workgroup_size(8, 8)\nfn main(@builtin(global_invocation_id) id: vec3u) {\n    if (!gpufx_in_bounds(id)) { return; }\n    let p = vec2i(id.xy);\n    gpufx_write(id, vec4f(mix(textureLoad(first, p, 0).rgb, textureLoad(second, p, 0).rgb, params.progress), 1.0));\n}\n";
        std::fs::write(package.join("manifest.json"), manifest).unwrap();
        std::fs::write(package.join("shaders/main.wgsl"), shader).unwrap();
        let (width, height) = (16u32, 8u32);
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root.clone(), library])), width, height).expect("a compositor");
        // From: solid red on the left half, empty on the right. To: half-faded (opacity 0.5) white
        // on the left half, solid white on the right half.
        let picture = |pixel: &dyn Fn(u32) -> [u8; 4]| {
            let rgba = (0..height).flat_map(|_| (0..width).flat_map(|x| pixel(x))).collect();
            StillPicture { width, height, rgba, has_alpha: true }
        };
        let from_picture = picture(&|x| if x < width / 2 { [255, 0, 0, 255] } else { [0, 0, 0, 0] });
        let to_picture = picture(&|x| if x < width / 2 { [128, 128, 128, 128] } else { [255, 255, 255, 255] });
        let mut ids = Vec::new();
        for still in [&from_picture, &to_picture] {
            let id = compositor.acquire().unwrap();
            let mut image = Image::upload(&compositor.gpu, still).expect("an upload");
            image.premultiplied = true;
            compositor.images[id.0] = image;
            ids.push(id);
        }
        let progress = Progress { elapsed: Time::from_ticks(1), total: Time::from_ticks(2) };
        let at = FrameContext { index: 0, time: Time::from_ticks(0) };
        let mixed = compositor.transition("packages/test/opaque-mix", &Map::new(), ids[0], ids[1], progress, at).expect("a transition");
        let mut rgba = Vec::new();
        compositor.read(mixed, &mut rgba).expect("read");
        let _ = std::fs::remove_dir_all(&root);
        let at_x = |x: u32| &rgba[(x * 4) as usize..(x * 4 + 4) as usize];
        let near = |got: u8, want: u8| got.abs_diff(want) <= 3;
        // Left: red over half-faded white, halfway: alpha (1 + 0.5) / 2.
        let left = at_x(2);
        assert!(near(left[3], 191) && near(left[0], 191) && near(left[1], 64), "the opacity of the side going in is kept: {left:?}");
        // Right: nothing over solid white, halfway: half covered white, not solid grey.
        let right = at_x(width - 2);
        assert!(near(right[3], 128) && near(right[0], 128), "a pixel empty on one side is half covered: {right:?}");
    }

    #[test]
    fn karaoke_steps_are_drawn_when_shown_and_left_to_the_cache() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 64, 36).expect("a compositor");
        let mut text = TextContent::new("one two three", 0.1);
        let active = engine::KaraokeLook { color: Some([255, 0, 0, 255]), ..engine::KaraokeLook::default() };
        text.karaoke = Some(engine::TextKaraoke { mode: engine::KaraokeMode::Color, active: Some(active), ..engine::TextKaraoke::default() });
        let clip = engine::edit::text_clip(Time::ZERO, Time::from_ticks(90_000), text);
        let mut decoder = compositor.open_decoder(&clip).expect("a decoder");
        assert_eq!(compositor.text_rasterizations(), 0, "no step is drawn before it is shown");
        let mut kept = Vec::new();
        for time in [0, 1, 20_000, 20_001, 50_000, 89_000] {
            let mut frame = decoder.frame_at(Time::from_ticks(time)).expect("a frame");
            compositor.resolve_frame(&mut frame, ClipClock { elapsed: Time::ZERO, duration: Time::from_ticks(90_000) }).expect("a drawn step");
            assert!(matches!(frame, SourceFrame::Still(_)), "at {time}");
            kept.push(frame);
        }
        let drawn = compositor.text_rasterizations();
        assert!((2..=4).contains(&drawn), "each step shown is drawn once, not every step: {drawn}");
        assert!(matches!(decoder.frame_at(Time::from_ticks(89_001)).expect("a frame"), SourceFrame::Still(_)), "the step just shown is taken without the cache");
        drop(kept);
        assert!(compositor.stills.values().all(|cached| Arc::strong_count(&cached.still) == 1), "the decoder holds no step picture, so the cache can let them go");
        drop(decoder);
    }

    #[test]
    fn a_typed_text_moves_while_its_enter_plays_then_is_the_still_text() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 320, 180).expect("a compositor");
        let text = TextContent::new("HHHH", 0.2);
        let mut clip = engine::edit::text_clip(Time::ZERO, Time::from_ticks(270_000), text.clone());
        clip.animation.enter = Some(engine::AnimationRef { preset: "typewriter".to_owned(), duration: Time::from_ticks(90_000) });
        let mut decoder = compositor.open_decoder(&clip).expect("a decoder");
        let clock = |elapsed: i64| ClipClock { elapsed: Time::from_ticks(elapsed), duration: Time::from_ticks(270_000) };
        let mut at = |compositor: &mut D3d12Compositor, elapsed: i64| {
            let mut frame = decoder.frame_at(Time::from_ticks(elapsed)).expect("a frame");
            assert!(matches!(frame, SourceFrame::Units(_)), "drawn when shown");
            compositor.resolve_frame(&mut frame, clock(elapsed)).expect("a drawn frame");
            let SourceFrame::Still(still) = frame else { panic!("a still once drawn") };
            still
        };
        let read = |compositor: &D3d12Compositor, still: &StillImage| {
            let buffer = readback_buffer(&compositor.gpu, still.image.width, still.image.height);
            let mut rgba = Vec::new();
            still.image.read_rgba(&compositor.gpu, &buffer, &mut rgba).expect("read back");
            rgba
        };
        let middle = at(&mut compositor, 45_000);
        let again = at(&mut compositor, 45_001);
        assert!(Arc::ptr_eq(&middle, &again), "a held pose is drawn once");
        let last = at(&mut compositor, 200_000);
        let still = compositor.load_text(&clip, &text, &[], &[]).expect("the still text");
        assert!(Arc::ptr_eq(&last, &still), "after its enter the text is the still picture");
        let (middle_pixels, still_pixels) = (read(&compositor, &middle), read(&compositor, &still));
        let ink = |pixels: &[u8]| pixels.chunks(4).filter(|p| p[3] > 64).count();
        assert!(ink(&middle_pixels) > 0 && ink(&middle_pixels) < ink(&still_pixels), "half typed: {} of {}", ink(&middle_pixels), ink(&still_pixels));
    }

    #[test]
    fn karaoke_scale_grows_the_active_word_and_eases_back() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 320, 180).expect("a compositor");
        let mut text = TextContent::new("HH HH HH", 0.15);
        let active = engine::KaraokeLook { scale: Some(2.0), ..engine::KaraokeLook::default() };
        text.karaoke = Some(engine::TextKaraoke { mode: engine::KaraokeMode::Scale, active: Some(active), ..engine::TextKaraoke::default() });
        let clip = engine::edit::text_clip(Time::ZERO, Time::from_ticks(90_000), text.clone());
        let mut decoder = compositor.open_decoder(&clip).expect("a decoder");
        let mut at = |compositor: &mut D3d12Compositor, time: i64| {
            let mut frame = decoder.frame_at(Time::from_ticks(time)).expect("a frame");
            compositor.resolve_frame(&mut frame, ClipClock { elapsed: Time::from_ticks(time), duration: Time::from_ticks(90_000) }).expect("a drawn frame");
            let SourceFrame::Still(still) = frame else { panic!("a still once drawn") };
            still
        };
        let read = |compositor: &D3d12Compositor, still: &StillImage| {
            let buffer = readback_buffer(&compositor.gpu, still.image.width, still.image.height);
            let mut rgba = Vec::new();
            still.image.read_rgba(&compositor.gpu, &buffer, &mut rgba).expect("read back");
            rgba.chunks(4).filter(|p| p[3] > 64).count()
        };
        let plain = compositor.load_text(&clip, &TextContent { karaoke: None, ..text.clone() }, &[], &[]).expect("the plain text");
        let plain_ink = read(&compositor, &plain);
        // Words by characters: the first is spoken from 0 to 30000 ticks.
        let start = at(&mut compositor, 0);
        let middle = at(&mut compositor, 15_000);
        let held = at(&mut compositor, 15_001);
        assert!(Arc::ptr_eq(&middle, &held), "a held scale is drawn once");
        let easing = at(&mut compositor, 1_500);
        let (start_ink, easing_ink, middle_ink) = (read(&compositor, &start), read(&compositor, &easing), read(&compositor, &middle));
        assert!(start_ink.abs_diff(plain_ink) * 20 < plain_ink, "at its start the word is its own size: {start_ink} of {plain_ink}");
        assert!(middle_ink > plain_ink * 3 / 2, "twice as large, the word has four times its ink: {middle_ink} of {plain_ink}");
        assert!(easing_ink > start_ink && easing_ink < middle_ink, "it grows smoothly: {start_ink} {easing_ink} {middle_ink}");
        let between = at(&mut compositor, 30_000);
        assert!(read(&compositor, &between).abs_diff(plain_ink) * 20 < plain_ink, "it is back to its size when the next word starts");
        let SourceDecoder::Steps(steps) = &decoder else { panic!("a karaoke decoder") };
        assert!(steps.scaled.lock().unwrap().is_none(), "with every word at its size the scaled picture is let go");
        let drawn = compositor.text_rasterizations();
        assert!(matches!(decoder.frame_at(Time::from_ticks(30_000)).expect("a frame"), SourceFrame::Still(_)), "a step at rest is taken without drawing or the cache");
        assert_eq!(compositor.text_rasterizations(), drawn);
    }

    #[test]
    fn a_tumbling_text_keeps_its_frames_out_of_the_still_cache() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 320, 180).expect("a compositor");
        let text = TextContent::new("Hgjy", 0.2);
        let mut clip = engine::edit::text_clip(Time::ZERO, Time::from_ticks(270_000), text.clone());
        clip.animation.enter = Some(engine::AnimationRef { preset: "tumble".to_owned(), duration: Time::from_ticks(90_000) });
        let mut decoder = compositor.open_decoder(&clip).expect("a decoder");
        let clock = |elapsed: i64| ClipClock { elapsed: Time::from_ticks(elapsed), duration: Time::from_ticks(270_000) };
        let mut shown: Option<SourceFrame> = None;
        let mut grown = false;
        for frame_number in 0..30 {
            let elapsed = 3_000 * frame_number;
            let mut frame = decoder.frame_at(Time::from_ticks(elapsed)).expect("a frame");
            compositor.resolve_frame(&mut frame, clock(elapsed)).expect("a drawn frame");
            let SourceFrame::Still(still) = &frame else { panic!("a still once drawn") };
            grown |= still.margin.1 > 0.0;
            assert!(Arc::strong_count(still) <= 3, "held by this frame, the clip's last frame and no more");
            shown = Some(frame);
        }
        assert!(compositor.text_rasterizations() > 10, "the frames moved");
        assert!(grown, "a tumbling character that leaves the picture grows it");
        assert_eq!(compositor.stills.len(), 0, "no moving frame went into the still cache");
        drop(shown);
        let mut frame = decoder.frame_at(Time::from_ticks(200_000)).expect("a frame");
        compositor.resolve_frame(&mut frame, clock(200_000)).expect("the rest frame");
        let SourceFrame::Still(still) = &frame else { panic!("a still once drawn") };
        assert_eq!(still.margin, (0.0, 0.0));
        assert_eq!(compositor.stills.len(), 1, "at rest it is the still text, kept like an image");
    }

    #[test]
    fn an_animated_webp_plays_its_frames_looping_and_keeps_them_out_of_the_still_cache() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 320, 180).expect("a compositor");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/animated.webp");
        let mut clip = engine::edit::text_clip(Time::ZERO, Time::from_ticks(270_000), TextContent::new("x", 0.1));
        clip.text = None;
        clip.source = fixture.to_string_lossy().into_owned();
        let mut decoder = compositor.open_decoder(&clip).expect("a decoder");
        let mut second = compositor.open_decoder(&clip).expect("a second decoder");
        let (SourceDecoder::Animated(first), SourceDecoder::Animated(other)) = (&decoder, &second) else { panic!("an animated decoder") };
        assert!(Arc::ptr_eq(&first.picture, &other.picture), "two clips of a file share its decoded frames");
        let clock = ClipClock { elapsed: Time::ZERO, duration: Time::from_ticks(270_000) };
        let mut origins = Vec::new();
        // 0, 150, 400 and 650 ms: frames 0, 1, 2, then 0 again once the 600 ms loop repeats.
        for ms in [0, 150, 400, 650] {
            let mut frame = decoder.frame_at(Time::from_ticks(ms * 90)).expect("a frame");
            assert!(matches!(frame, SourceFrame::Animated { .. }), "a new frame is uploaded when shown, at {ms} ms");
            compositor.resolve_frame(&mut frame, clock).expect("an uploaded frame");
            let SourceFrame::Still(still) = &frame else { panic!("a still once uploaded") };
            assert!(still.has_alpha);
            origins.push(still.origin.clone().expect("an origin"));
        }
        assert!(origins[0].ends_with("#0") && origins[1].ends_with("#1") && origins[2].ends_with("#2") && origins[3].ends_with("#0"), "{origins:?}");
        assert!(matches!(decoder.frame_at(Time::from_ticks(660 * 90)).expect("a frame"), SourceFrame::Still(_)), "the frame just shown is not uploaded again");
        assert_eq!(compositor.stills.len(), 0, "no animated frame went into the still cache");
        let _ = second.wait_idle();
        drop((decoder, second));
        assert!(compositor.animations.values().all(|(_, picture)| picture.strong_count() == 0), "the frames go with the last clip");
    }

    /// A clip of the image file `path`, as a picture clip of the timeline is.
    fn image_clip(path: &Path) -> Clip {
        let mut clip = engine::edit::text_clip(Time::ZERO, Time::from_ticks(270_000), TextContent::new("x", 0.1));
        clip.text = None;
        clip.source = path.to_string_lossy().into_owned();
        clip
    }

    #[test]
    fn a_broken_image_is_not_decoded_again_until_the_file_changes() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 320, 180).expect("a compositor");
        let folder = std::env::temp_dir().join(format!("gpufx-broken-still-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let path = folder.join("broken.png");
        std::fs::write(&path, b"not a png at all").expect("the broken file");
        let clip = image_clip(&path);
        let first = compositor.open_decoder(&clip).err().expect("a broken image fails").0;
        let decodes = compositor.still_decodes();
        assert!(decodes > 0);
        let second = compositor.open_decoder(&clip).err().expect("it still fails").0;
        assert_eq!(second, first, "the same error");
        assert_eq!(compositor.still_decodes(), decodes, "the failure is remembered, not decoded again");
        std::fs::write(&path, b"still not a png, but longer").expect("the changed file");
        assert!(compositor.open_decoder(&clip).is_err());
        assert!(compositor.still_decodes() > decodes, "a changed file is decoded again");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn an_image_that_cannot_be_read_for_now_is_tried_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 320, 180).expect("a compositor");
        let folder = std::env::temp_dir().join(format!("gpufx-locked-still-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let path = folder.join("locked.png");
        std::fs::write(&path, b"not a png at all").expect("the file");
        let clip = image_clip(&path);
        // Held open by another program with no sharing: reading fails for now.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).expect("held");
        assert!(compositor.open_decoder(&clip).is_err());
        let decodes = compositor.still_decodes();
        drop(held);
        assert!(compositor.open_decoder(&clip).is_err(), "still broken");
        assert!(compositor.still_decodes() > decodes, "a read error is not remembered: the file is read again");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn closing_stops_an_image_before_it_is_decoded() {
        let Some((gpu, _)) = overlay_on_hardware() else { return };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../external/FFmpegGpuFilter");
        let mut compositor = D3d12Compositor::new(Arc::new(gpu), Arc::new(ProjectPaths::new(Path::new("project.json"), vec![root])), 320, 180).expect("a compositor");
        let closing = Arc::new(AtomicBool::new(true));
        compositor.set_closing(closing.clone());
        let clip = image_clip(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/animated.webp"));
        let error = compositor.open_decoder(&clip).err().expect("closing stops it").0;
        assert!(crate::decoder::is_cancelled(&error), "{error}");
        assert_eq!(compositor.still_decodes(), 0, "nothing was decoded");
        closing.store(false, Ordering::Relaxed);
        assert!(compositor.open_decoder(&clip).is_ok(), "a cancel is not remembered as a broken file");
    }

    #[test]
    fn a_margin_grows_the_place_around_its_middle() {
        let rect = engine::PlacedRect { x: 0.2, y: 0.4, width: 0.5, height: 0.1 };
        assert_eq!(with_margin(rect, (0.0, 0.0)), rect);
        let grown = with_margin(rect, (0.1, 0.5));
        assert!((grown.width - 0.6).abs() < 1e-12 && (grown.height - 0.2).abs() < 1e-12, "{grown:?}");
        assert!((grown.x + grown.width / 2.0 - 0.45).abs() < 1e-12 && (grown.y + grown.height / 2.0 - 0.45).abs() < 1e-12, "the same middle: {grown:?}");
    }

    #[test]
    fn a_stored_clock_value_is_dropped_only_where_the_package_declares_it() {
        let stored = params(json!({ "clip_time": 9, "clip_duration": 9, "amp": 1 }));
        let both = ClockParams { time: true, duration: true };
        assert_eq!(both.user_params(&stored).into_owned(), params(json!({ "amp": 1 })));
        let only_time = ClockParams { time: true, duration: false };
        assert_eq!(only_time.user_params(&stored).into_owned(), params(json!({ "clip_duration": 9, "amp": 1 })));
        assert_eq!(ClockParams::default().user_params(&stored).into_owned(), stored, "a package without a clock keeps today's behaviour");
    }

    #[test]
    fn a_number_change_keeps_the_graph_shape() {
        assert_eq!(graph_shape("blur", &params(json!({ "radius": 2 }))), graph_shape("blur", &params(json!({ "radius": 40.5 }))));
        assert_eq!(graph_shape("c", &params(json!({ "tint": [1, 0, 0, 1] }))), graph_shape("c", &params(json!({ "tint": [0, 1, 0, 1] }))));
    }

    #[test]
    fn a_new_package_name_set_or_text_rebuilds_the_graph() {
        let base = graph_shape("blur", &params(json!({ "radius": 2 })));
        assert_ne!(base, graph_shape("sharpen", &params(json!({ "radius": 2 }))));
        assert_ne!(base, graph_shape("blur", &params(json!({}))), "a parameter left out goes back to its default");
        assert_ne!(graph_shape("g", &params(json!({ "expr": "x" }))), graph_shape("g", &params(json!({ "expr": "y" }))), "an expression needs new shaders");
    }

    #[test]
    fn only_changed_numbers_are_sent_to_the_graph() {
        let applied = params(json!({ "a": 1, "b": true, "c": [1, 2], "text": "x" }));
        let wanted = params(json!({ "a": 1, "b": false, "c": [1, 3], "text": "x" }));
        let changed: Vec<(&str, Vec<f64>)> = changed_numbers(&applied, &wanted).into_iter().map(|(name, numbers)| (name, numbers.unwrap())).collect();
        assert_eq!(changed, vec![("b", vec![0.0]), ("c", vec![1.0, 3.0])]);
    }

    #[test]
    fn a_value_that_is_not_a_number_is_reported() {
        let wanted = params(json!({ "a": { "nested": 1 } }));
        let changed = changed_numbers(&Map::new(), &wanted);
        assert!(changed[0].1.is_err());
    }

    #[test]
    fn a_failed_check_releases_the_output() {
        let released = Cell::new(None);
        let result = keep_output_unless(Err("wgpu error".to_owned()), 7, |image| released.set(Some(image)));
        assert_eq!(result, Err(RenderError("wgpu error".to_owned())));
        assert_eq!(released.get(), Some(7), "the caller has no handle to release");
    }

    #[test]
    fn an_unusable_input_takes_no_output_image() {
        let taken = Cell::new(false);
        let result = input_then_output(
            || Err::<i32, _>("unsupported colorspace".to_owned()),
            || {
                taken.set(true);
                Ok(7)
            },
        );
        assert_eq!(result, Err("unsupported colorspace".to_owned()));
        assert!(!taken.get(), "the image would never be released");
    }

    #[test]
    fn a_usable_input_gets_its_output_image() {
        assert_eq!(input_then_output(|| Ok::<_, String>(1), || Ok(7)), Ok((1, 7)));
    }

    #[test]
    fn a_passed_check_keeps_the_output() {
        let released = Cell::new(None);
        let result = keep_output_unless(Ok(()), 7, |image: i32| released.set(Some(image)));
        assert_eq!(result, Ok(7));
        assert_eq!(released.get(), None);
    }
}
