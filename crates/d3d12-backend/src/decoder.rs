//! Sequential video decoding with D3D12VA through libav*. Same approach as the POC's decoder,
//! reduced to what the renderer needs. Streams D3D12VA cannot decode (H.264 4:2:2, ProRes...) and
//! surfaces in layouts other than NV12 or P010 go through [`software`], which converts and
//! uploads them, so every frame reaches the renderer as an NV12 or P010 D3D12 surface.
//!
//! A frame carries its own size: a source whose size changes midway (FFmpeg makes a new pool
//! when the stream's headers change) gives frames of the new size, which the renderer places by
//! their own shape.
//!
//! [`SequentialDecoder::frame_at`] walks forward, and seeks when the time asked for cannot be reached
//! going forward or is far enough ahead that decoding everything in between would stall. Times
//! outside the source hold its first or last frame.

use std::ffi::{c_void, CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine::render::{Decoder, RenderError};
use engine::Time;
use gpufx_core::{ChromaLocation, ColorInfo, Matrix, PixelFormat, Primaries, Range, Transfer};
use windows::core::Interface;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12Fence};

use crate::ffi::{self, check, describe_error};

mod reverse;
mod software;
pub use reverse::ReverseDecoder;

/// Frames the consumer may hold on top of what the decoder needs for references.
const EXTRA_HW_FRAMES: i32 = 8;
const TICKS_PER_SECOND: i128 = engine::TICKS_PER_SECOND as i128;
/// How far ahead of the decoded position, in seconds of stream time, a request may be and still be
/// reached by decoding through instead of seeking.
const FORWARD_SEEK_SECONDS: i64 = 2;

/// The end of the error text of a decode stopped through [`SequentialDecoder::set_abort`].
const DECODE_CANCELLED: &str = "decoding was cancelled";

/// Whether `message`, possibly with context added in front of it, reports a cancelled decode.
pub fn is_cancelled(message: &str) -> bool {
    message.ends_with(DECODE_CANCELLED)
}

/// The error of a request stopped before it decoded, which [`is_cancelled`] recognises.
pub(crate) fn cancelled_error() -> String {
    DECODE_CANCELLED.to_owned()
}

/// How long ago a frame may have been published for a newer request to still cancel the decode in
/// progress. Older than this, the screen is stale, so the decode runs on until it shows something:
/// a drag over a slow source then gets a picture about every this long, instead of none.
const PUBLISH_FRESH_WITHIN: Duration = Duration::from_millis(500);

/// When the last frame was published, shared between the compositor that publishes and the decoders
/// that decide whether a newer request may cancel them.
#[derive(Debug)]
pub struct PublishClock {
    origin: Instant,
    /// Milliseconds after `origin` of the last publish, or `u64::MAX` before the first.
    last: std::sync::atomic::AtomicU64,
}

impl Default for PublishClock {
    fn default() -> Self {
        Self { origin: Instant::now(), last: std::sync::atomic::AtomicU64::new(u64::MAX) }
    }
}

impl PublishClock {
    /// Records that a frame was published now.
    pub fn mark(&self) {
        self.last.store(self.origin.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    /// Whether a frame was published within [`PUBLISH_FRESH_WITHIN`].
    pub(crate) fn is_fresh(&self) -> bool {
        match self.last.load(Ordering::Relaxed) {
            u64::MAX => false,
            at => (self.origin.elapsed().as_millis() as u64).saturating_sub(at) <= PUBLISH_FRESH_WITHIN.as_millis() as u64,
        }
    }
}

/// Whether a decode that has run for `elapsed` should stop. Closing always stops it. A newer request
/// stops it once the grace has passed, but only while a frame was published recently: otherwise
/// every request of a slow drag would be cancelled in turn and nothing would ever be shown.
pub(crate) fn should_abort(newer_waits: bool, closing: bool, elapsed: Duration, grace: Duration, recently_published: bool) -> bool {
    closing || (newer_waits && elapsed >= grace && recently_published)
}

/// Source frames a request must move past the previous one, while the preview plays, to switch to
/// decoding keyframes only (see [`SequentialDecoder::set_fast_preview`]).
const INTRA_ENTER_FRAMES: u64 = 4;
/// Source frames below which a playing preview goes back to decoding every frame. Between the two
/// the mode stays as it is, so a step near the limit does not flip it on every request.
const INTRA_LEAVE_FRAMES: u64 = 3;

/// Whether the next request decodes keyframes only, given the current mode, whether the preview
/// plays, how far the request moved from the previous one and the stream's frame step.
fn intra_wanted(current: bool, playing: bool, step: Option<u64>, frame_step: i64) -> bool {
    let Ok(frame_step) = u64::try_from(frame_step) else { return false };
    if !playing || frame_step == 0 {
        return false;
    }
    match step {
        Some(step) if step > INTRA_ENTER_FRAMES * frame_step => true,
        Some(step) if step < INTRA_LEAVE_FRAMES * frame_step => false,
        _ => current,
    }
}

/// What `seek_target` should be after a request ended with `held` empty or not. A seek that
/// decoded no frame must not leave its target behind: the next request would take it for a landing
/// to continue from and report that no frame could be decoded.
fn seek_target_after_attempt(held_is_none: bool, seek_target: Option<i64>) -> Option<i64> {
    if held_is_none {
        None
    } else {
        seek_target
    }
}

/// The stream timestamp of `ticks` of source time, rounded to the nearest unit of the time base
/// `num / den` (flooring would pick the frame before when the stream rounds its timestamps up, as
/// MKV's 1/1000 does), added to `start_pts`.
pub(crate) fn stream_pts(ticks: i64, num: i32, den: i32, start_pts: i64) -> i64 {
    let k = TICKS_PER_SECOND * i128::from(num);
    let offset = (2 * i128::from(ticks) * i128::from(den) + k).div_euclid(2 * k);
    start_pts.saturating_add(offset as i64)
}

/// Whether seeking to `target` beats decoding forward from `position`, the newest decoded frame.
/// `keyframe` looks up the keyframe a seek would land on, when the demuxer's index knows it; a seek
/// landing at or behind `position` would decode frames already decoded. `min_distance` is the
/// distance below which a seek has already been seen to land behind the position.
fn forward_seek_pays(position: i64, target: i64, threshold: i64, min_distance: Option<i64>, keyframe: impl FnOnce() -> Option<i64>) -> bool {
    let distance = target.saturating_sub(position);
    if distance <= threshold {
        return false;
    }
    // The index is exact, so it comes first; the learned distance only stands in for a missing one.
    match keyframe() {
        Some(keyframe) => keyframe > position,
        None => !min_distance.is_some_and(|min| distance <= min),
    }
}

/// Decides what follows a seek to `point` for `target`, given the first decoded frame: `Some(next)`
/// seeks again to the earlier `next`, because the frame shown at `target` lies before the landing
/// and decoding forward would have shown it. `origin` bounds the search: for a forward seek the
/// frame held before it (a keyframe not after it always exists), for a seek from nothing the start
/// of the stream (nothing earlier exists).
fn forward_retry_point(landing: Option<i64>, target: i64, point: i64, origin: i64, threshold: i64) -> Option<i64> {
    if landing.is_some_and(|landing| landing <= target) || point <= origin {
        return None;
    }
    let retreat = target.saturating_sub(point).max(threshold).saturating_mul(2);
    Some(target.saturating_sub(retreat).max(origin))
}

/// `FF_THREAD_SLICE` of libavcodec/avcodec.h.
const FF_THREAD_SLICE: i32 = 2;

/// `AVERROR(ENOSYS)` with the MSVC C runtime, where ENOSYS is 40.
const AVERROR_ENOSYS: i32 = -40;

/// The message of a failed decoding call. FFmpeg's native AV1 decoder has no software path and
/// fails with ENOSYS when the GPU has no D3D12VA AV1 decoder: said plainly.
fn decode_error(native_av1: bool, what: &str, status: i32) -> String {
    if native_av1 && status == AVERROR_ENOSYS {
        return format!("this GPU cannot decode AV1 (it has no D3D12VA AV1 decoder; {what} failed: {})", describe_error(status));
    }
    format!("{what} failed: {}", describe_error(status))
}

/// D3D12 when the decoder offers it, else the first software format: the stream then decodes in
/// software and [`software::FrameConverter`] uploads its pictures. FFmpeg calls this again without
/// D3D12 when the GPU turns the stream's profile down.
unsafe extern "C" fn choose_d3d12_format(_context: *mut ffi::AVCodecContext, formats: *const ffi::AVPixelFormat) -> ffi::AVPixelFormat {
    let mut offered = Vec::new();
    let mut current = formats;
    while *current != ffi::AV_PIX_FMT_NONE {
        offered.push(*current);
        current = current.add(1);
    }
    pick_format(&offered, |format| {
        let descriptor = ffi::av_pix_fmt_desc_get(format);
        !descriptor.is_null() && (*descriptor).flags & ffi::AV_PIX_FMT_FLAG_HWACCEL != 0
    })
}

/// D3D12 when `offered` has it, else the first format that `is_hardware` does not call a
/// hardware surface; `AV_PIX_FMT_NONE` when there is neither.
fn pick_format(offered: &[ffi::AVPixelFormat], is_hardware: impl Fn(ffi::AVPixelFormat) -> bool) -> ffi::AVPixelFormat {
    if offered.contains(&ffi::AV_PIX_FMT_D3D12) {
        return ffi::AV_PIX_FMT_D3D12;
    }
    offered.iter().copied().find(|format| !is_hardware(*format)).unwrap_or(ffi::AV_PIX_FMT_NONE)
}

/// Whether a stream whose header says `format` is likely decoded by D3D12VA as NV12 or P010:
/// 4:2:0 in 8 or 10 bits. Others most likely decode in software, which wants threads.
fn likely_hardware(format: ffi::AVPixelFormat) -> bool {
    matches!(format, ffi::AV_PIX_FMT_YUV420P | ffi::AV_PIX_FMT_YUVJ420P | ffi::AV_PIX_FMT_YUV420P10LE | ffi::AV_PIX_FMT_NV12 | ffi::AV_PIX_FMT_P010LE | ffi::AV_PIX_FMT_NONE)
}

/// Waits until the GPU no longer uses the D3D12 surface of `frame`, freshly taken from a pool: it
/// may still be read by work on its last picture, which FFmpeg's upload does not wait for.
///
/// # Safety
/// `frame` must be a valid D3D12 frame.
pub(crate) unsafe fn wait_for_surface(frame: *const ffi::AVFrame) -> Result<(), String> {
    let sync = &(*((*frame).data[0] as *const ffi::AVD3D12VAFrame)).sync_ctx;
    let raw = sync.fence.cast::<c_void>();
    if let Some(fence) = ID3D12Fence::from_raw_borrowed(&raw) {
        fence.SetEventOnCompletion(sync.fence_value, HANDLE::default()).map_err(|e| format!("waiting for a pool surface failed: {e}"))?;
    }
    Ok(())
}

/// Keeps a reference to the D3D12 frame the decoder started last, so its fence can be waited for.
/// A frame decoded in software has no fence: its data are the samples.
unsafe extern "C" fn track_started_frame(context: *mut ffi::AVCodecContext, frame: *mut ffi::AVFrame, flags: std::ffi::c_int) -> std::ffi::c_int {
    let status = ffi::avcodec_default_get_buffer2(context, frame, flags);
    if status >= 0 {
        let slot = (*context).opaque.cast::<*mut ffi::AVFrame>();
        ffi::av_frame_free(slot);
        if (*frame).format == ffi::AV_PIX_FMT_D3D12 {
            *slot = ffi::av_frame_clone(frame);
        }
    }
    status
}

/// A decoded frame: one reference to its D3D12 texture slice.
pub struct DecodedFrame {
    frame: *mut ffi::AVFrame,
    /// Presentation timestamp in the stream's time base.
    pub pts: i64,
    /// NV12 or P010: how the texture stores the picture.
    format: PixelFormat,
    /// Clockwise quarter turns that show the picture upright (see [`crate::orientation`]).
    turns: u8,
    /// The shape to show instead of the frame's own: a proxy's original (see [`crate::ProxyFile`]).
    aspect: Option<f64>,
    /// The file the frame was decoded from, set by [`crate::SourceDecoder`]: with `pts` it names
    /// the frame, for the matte cache.
    pub origin: Option<Arc<str>>,
}

impl DecodedFrame {
    fn descriptor(&self) -> &ffi::AVD3D12VAFrame {
        // SAFETY: frames from this decoder are AV_PIX_FMT_D3D12, whose data[0] is the descriptor,
        // and it lives as long as the frame reference held by self.
        unsafe { &*((*self.frame).data[0] as *const ffi::AVD3D12VAFrame) }
    }

    /// Another reference to the same frame.
    fn reference(&self) -> Result<Self, String> {
        // SAFETY: self.frame is valid; av_frame_clone makes a new reference or returns null.
        let frame = unsafe { ffi::av_frame_clone(self.frame) };
        if frame.is_null() {
            return Err("av_frame_clone failed".to_owned());
        }
        Ok(Self { frame, pts: self.pts, format: self.format, turns: self.turns, aspect: self.aspect, origin: self.origin.clone() })
    }

    /// `ID3D12Resource *` of the frame, borrowed.
    pub fn texture_ptr(&self) -> *mut c_void {
        self.descriptor().texture.cast()
    }

    /// Array slice of the frame in [`Self::texture_ptr`].
    pub fn subresource_index(&self) -> u32 {
        self.descriptor().subresource_index as u32
    }

    /// `ID3D12Fence *` of the frame, borrowed.
    pub fn fence_ptr(&self) -> *mut c_void {
        self.descriptor().sync_ctx.fence.cast()
    }

    /// The value [`Self::fence_ptr`] reaches when the last user of the frame has finished.
    pub fn fence_value(&self) -> u64 {
        self.descriptor().sync_ctx.fence_value
    }

    /// Records that a later user signals the fence at `value`, as FFmpeg's `sync_ctx` expects.
    pub fn raise_fence_value(&mut self, value: u64) {
        // SAFETY: data[0] is the descriptor of this frame, which FFmpeg lets the frame's user
        // update; every reference to the frame shares it.
        unsafe {
            let descriptor = (*self.frame).data[0] as *mut ffi::AVD3D12VAFrame;
            (*descriptor).sync_ctx.fence_value = (*descriptor).sync_ctx.fence_value.max(value);
        }
    }

    pub fn width(&self) -> u32 {
        // SAFETY: self.frame is valid for the lifetime of self.
        unsafe { (*self.frame).width as u32 }
    }

    pub fn height(&self) -> u32 {
        // SAFETY: self.frame is valid for the lifetime of self.
        unsafe { (*self.frame).height as u32 }
    }

    /// Width over height of the picture as it is shown: the sample aspect ratio of the frame
    /// applied and the turn of the stream, the same rule as the thumbnails.
    pub fn display_aspect(&self) -> f64 {
        if let Some(aspect) = self.aspect {
            return aspect;
        }
        // SAFETY: self.frame is valid for the lifetime of self.
        let sample_aspect = unsafe { (*self.frame).sample_aspect_ratio };
        let stored = ffi::display_aspect(self.width() as i32, self.height() as i32, sample_aspect);
        if self.turns % 2 == 1 {
            1.0 / stored
        } else {
            stored
        }
    }

    /// The pixel format of the texture, NV12 or P010.
    pub fn pixel_format(&self) -> PixelFormat {
        self.format
    }

    /// Clockwise quarter turns that show the picture upright; the texture is stored unturned.
    pub fn turns(&self) -> u8 {
        self.turns
    }

    /// The colour description for gpufx, with the same defaults as FFmpeg's vf_gpufx.
    pub fn color_info(&self) -> Result<ColorInfo, String> {
        // SAFETY: self.frame is valid for the lifetime of self.
        unsafe { frame_color_info(self.frame) }
    }
}

/// The colour description of a decoded frame for gpufx, with the same defaults as FFmpeg's
/// vf_gpufx. The preview (`DecodedFrame::color_info`) and the thumbnails both read it here, so
/// the two agree on the matrix, range and transfer of untagged sources.
///
/// # Safety
/// `frame` must be a valid frame.
pub(crate) unsafe fn frame_color_info(frame: *const ffi::AVFrame) -> Result<ColorInfo, String> {
    let (colorspace, color_range, chroma_location) = ((*frame).colorspace, (*frame).color_range, (*frame).chroma_location);
    let (trc, primaries) = ((*frame).color_trc, (*frame).color_primaries);
    let peak_nits = frame_peak_nits(frame);
    let matrix = match colorspace {
        ffi::AVCOL_SPC_BT709 => Matrix::Bt709,
        ffi::AVCOL_SPC_BT2020_NCL => Matrix::Bt2020,
        // Unknown matrices are BT.601 for swscale too.
        ffi::AVCOL_SPC_UNSPECIFIED | ffi::AVCOL_SPC_BT470BG | ffi::AVCOL_SPC_SMPTE170M => Matrix::Bt601,
        other => return Err(format!("colorspace {other} has no matrix in gpufx")),
    };
    let range = if color_range == ffi::AVCOL_RANGE_JPEG { Range::Full } else { Range::Limited };
    let chroma_location = match chroma_location {
        ffi::AVCHROMA_LOC_CENTER => ChromaLocation::Center,
        ffi::AVCHROMA_LOC_TOPLEFT => ChromaLocation::TopLeft,
        ffi::AVCHROMA_LOC_TOP => ChromaLocation::Top,
        ffi::AVCHROMA_LOC_BOTTOMLEFT => ChromaLocation::BottomLeft,
        ffi::AVCHROMA_LOC_BOTTOM => ChromaLocation::Bottom,
        ffi::AVCHROMA_LOC_LEFT => ChromaLocation::Left,
        // Unspecified: H.264 and MPEG-2 convention for limited range, JPEG convention for full.
        _ if range == Range::Full => ChromaLocation::Center,
        _ => ChromaLocation::Left,
    };
    Ok(ColorInfo { matrix, range, chroma_location, premultiplied: false, transfer: transfer_of(trc), primaries: primaries_of(primaries), peak_nits })
}

/// The transfer of an FFmpeg `color_trc`: everything that is neither PQ nor HLG is treated as SDR.
pub(crate) fn transfer_of(trc: ffi::AVColorTransferCharacteristic) -> Transfer {
    match trc {
        ffi::AVCOL_TRC_SMPTE2084 => Transfer::Pq,
        ffi::AVCOL_TRC_ARIB_STD_B67 => Transfer::Hlg,
        _ => Transfer::Sdr,
    }
}

/// The primaries of an FFmpeg `color_primaries`: BT.2020, or BT.709 for everything else (BT.601
/// primaries are close enough to BT.709 that nothing converts them, as before).
pub(crate) fn primaries_of(primaries: ffi::AVColorPrimaries) -> Primaries {
    if primaries == ffi::AVCOL_PRI_BT2020 {
        Primaries::Bt2020
    } else {
        Primaries::Bt709
    }
}

/// The content peak of `frame` in cd/m2: MaxCLL of its content light level, else the peak of its
/// mastering display, else 0 (unknown).
///
/// # Safety
/// `frame` must be a valid frame.
pub(crate) unsafe fn frame_peak_nits(frame: *const ffi::AVFrame) -> u32 {
    let light = ffi::av_frame_get_side_data(frame, ffi::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
    if !light.is_null() && (*light).size >= std::mem::size_of::<ffi::AVContentLightMetadata>() {
        let max_cll = (*((*light).data as *const ffi::AVContentLightMetadata)).max_cll;
        if max_cll > 0 {
            return max_cll;
        }
    }
    let mastering = ffi::av_frame_get_side_data(frame, ffi::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    if !mastering.is_null() && (*mastering).size >= std::mem::size_of::<ffi::AVMasteringDisplayMetadata>() {
        let metadata = &*((*mastering).data as *const ffi::AVMasteringDisplayMetadata);
        let peak = metadata.max_luminance;
        if metadata.has_luminance != 0 && peak.num > 0 && peak.den > 0 {
            return (f64::from(peak.num) / f64::from(peak.den)).round() as u32;
        }
    }
    0
}

impl Drop for DecodedFrame {
    fn drop(&mut self) {
        // SAFETY: self.frame came from av_frame_alloc or av_frame_clone and is not used afterwards.
        unsafe { ffi::av_frame_free(&mut self.frame) };
    }
}

/// The pictures a stream decodes to, as its header says, for sizing what is kept of them.
#[derive(Debug, Clone, Copy)]
struct PictureSize {
    width: i32,
    height: i32,
    /// More than 8 bits per sample: P010, two bytes a sample, instead of NV12.
    ten_bit: bool,
}

/// Decodes one source and answers "which frame is shown at this time".
pub struct SequentialDecoder {
    format_context: *mut ffi::AVFormatContext,
    codec_context: *mut ffi::AVCodecContext,
    packet: *mut ffi::AVPacket,
    /// Owned by the decoder; boxed because `codec_context.opaque` points at it.
    latest_started: Box<*mut ffi::AVFrame>,
    stream_index: i32,
    time_base: ffi::AVRational,
    start_pts: i64,
    /// The step between two frames in `time_base` units from the stream's frame rate; 0 if unknown.
    frame_step: i64,
    draining: bool,
    /// The frame shown at the last time asked for: the latest frame not after that time.
    held: Option<DecodedFrame>,
    /// The next frame after `held`, decoded to find out where `held` ends.
    lookahead: Option<DecodedFrame>,
    end_of_stream: bool,
    /// The target of the last seek; `None` before the first request.
    seek_target: Option<i64>,
    /// The timestamp of the first frame decoded after the last seek.
    landing_pts: Option<i64>,
    /// The longest jump so far whose seek landed at or behind the decoded position, because the
    /// keyframes are further apart than it. Shorter jumps decode through instead.
    min_forward_seek: Option<i64>,
    /// Set by the owner to stop the decode in progress. Absent for the export path.
    abort: Option<Arc<AtomicBool>>,
    /// Set when the owner is closing: stops the decode at once.
    closing: Option<Arc<AtomicBool>>,
    /// Without it, a newer request cancels whatever the clock would say.
    publish_clock: Option<Arc<PublishClock>>,
    /// How long a request runs before the flag can stop it.
    abort_grace: Duration,
    request_started: Instant,
    path: String,
    /// Clockwise quarter turns of the stream's display matrix.
    turns: u8,
    /// Whether the stream goes to FFmpeg's native AV1 decoder, which decodes through D3D12VA only.
    native_av1: bool,
    /// Set when this file is the preview proxy of another: the original's shape and frame times.
    proxy: Option<crate::ProxyFile>,
    /// Made at the first frame that is not an NV12 or P010 D3D12 surface.
    converter: Option<software::FrameConverter>,
    /// The queue that reads the frames (the compositor's). When set, [`Decoder::wait_idle`] makes
    /// that queue wait on the GPU instead of blocking the CPU.
    wait_queue: Option<ID3D12CommandQueue>,
    /// Set by the preview while it plays; see [`Self::set_fast_preview`]. Absent for the export path.
    fast_preview: Option<Arc<AtomicBool>>,
    /// Decoding keyframes only: the codec discards every other frame.
    intra: bool,
    /// The target of the previous request, to measure how far requests move.
    last_request: Option<i64>,
}

/// The step between two frames in `time_base` units for the first of the frame rates that is valid; 0 if none.
fn frame_step_of(time_base: ffi::AVRational, average: ffi::AVRational, real: ffi::AVRational) -> i64 {
    for rate in [average, real] {
        if rate.num > 0 && rate.den > 0 && time_base.num > 0 && time_base.den > 0 {
            let numerator = i128::from(time_base.den) * i128::from(rate.den);
            let denominator = i128::from(time_base.num) * i128::from(rate.num);
            let step = (numerator + denominator / 2) / denominator;
            if step > 0 {
                return i64::try_from(step).unwrap_or(0);
            }
        }
    }
    0
}

impl SequentialDecoder {
    /// Opens `path` for hardware decoding on `device`.
    pub fn open(path: &Path, device: &ID3D12Device) -> Result<Self, String> {
        Self::open_holding(path, device, &mut |_| 0)
    }

    /// [`SequentialDecoder::open`] with room for more frames kept alive by the caller: as many as
    /// `held` says for the size of the stream's pictures.
    fn open_holding(path: &Path, device: &ID3D12Device, held: &mut dyn FnMut(PictureSize) -> i32) -> Result<Self, String> {
        let path_text = path.to_str().ok_or_else(|| format!("{}: the path is not valid UTF-8", path.display()))?;
        let c_path = CString::new(path_text).map_err(|_| format!("{path_text}: the path contains NUL"))?;
        let mut decoder = Self {
            format_context: ptr::null_mut(),
            codec_context: ptr::null_mut(),
            packet: ptr::null_mut(),
            latest_started: Box::new(ptr::null_mut()),
            wait_queue: None,
            stream_index: -1,
            time_base: ffi::AVRational { num: 0, den: 1 },
            start_pts: 0,
            frame_step: 0,
            draining: false,
            held: None,
            lookahead: None,
            end_of_stream: false,
            seek_target: None,
            landing_pts: None,
            min_forward_seek: None,
            abort: None,
            closing: None,
            publish_clock: None,
            abort_grace: Duration::ZERO,
            request_started: Instant::now(),
            path: path_text.to_owned(),
            turns: 0,
            native_av1: false,
            proxy: None,
            converter: None,
            fast_preview: None,
            intra: false,
            last_request: None,
        };
        // SAFETY: on error, Drop releases whatever has been created so far.
        unsafe { decoder.initialize(&c_path, device, &mut |size| EXTRA_HW_FRAMES + held(size)) }.map_err(|e| format!("{path_text}: {e}"))?;
        Ok(decoder)
    }

    unsafe fn initialize(&mut self, path: &CStr, device: &ID3D12Device, extra_hw_frames: &mut dyn FnMut(PictureSize) -> i32) -> Result<(), String> {
        check(ffi::avformat_open_input(&mut self.format_context, path.as_ptr(), ptr::null(), ptr::null_mut()), "avformat_open_input")?;
        check(ffi::avformat_find_stream_info(self.format_context, ptr::null_mut()), "avformat_find_stream_info")?;

        let mut codec: *const ffi::AVCodec = ptr::null();
        self.stream_index = check(ffi::av_find_best_stream(self.format_context, ffi::AVMEDIA_TYPE_VIDEO, -1, -1, &mut codec, 0), "av_find_best_stream")?;
        let stream = *(*self.format_context).streams.add(self.stream_index as usize);
        if (*(*stream).codecpar).codec_id == ffi::AV_CODEC_ID_AV1 {
            // The preferred AV1 decoder, libdav1d, decodes in software only: the native one hands
            // the stream to D3D12VA.
            let native = ffi::avcodec_find_decoder_by_name(c"av1".as_ptr());
            if !native.is_null() {
                codec = native;
                self.native_av1 = true;
            }
        }
        self.time_base = (*stream).time_base;
        self.start_pts = if (*stream).start_time == ffi::NO_PTS { 0 } else { (*stream).start_time };
        self.turns = crate::orientation::stream_turns(stream);
        self.frame_step = frame_step_of(self.time_base, (*stream).avg_frame_rate, (*stream).r_frame_rate);

        self.codec_context = ffi::avcodec_alloc_context3(codec);
        if self.codec_context.is_null() {
            return Err("avcodec_alloc_context3 failed".to_owned());
        }
        check(ffi::avcodec_parameters_to_context(self.codec_context, (*stream).codecpar), "avcodec_parameters_to_context")?;

        let mut device_reference = ffi::av_hwdevice_ctx_alloc(ffi::AV_HWDEVICE_TYPE_D3D12VA);
        if device_reference.is_null() {
            return Err("av_hwdevice_ctx_alloc(D3D12VA) failed: this FFmpeg has no D3D12VA".to_owned());
        }
        let device_context = (*device_reference).data as *mut ffi::AVHWDeviceContext;
        let d3d12_context = (*device_context).hwctx as *mut ffi::AVD3D12VADeviceContext;
        // FFmpeg releases this interface when the device context goes away, so give it its own reference.
        (*d3d12_context).device = device.clone().into_raw().cast();
        if let Err(message) = check(ffi::av_hwdevice_ctx_init(device_reference), "av_hwdevice_ctx_init(D3D12VA)") {
            ffi::av_buffer_unref(&mut device_reference);
            return Err(message);
        }

        // avcodec_free_context unrefs this; our own reference ends here.
        (*self.codec_context).hw_device_ctx = device_reference;
        (*self.codec_context).get_format = Some(choose_d3d12_format);
        (*self.codec_context).get_buffer2 = Some(track_started_frame);
        (*self.codec_context).opaque = (&raw mut *self.latest_started).cast();
        let parameters = &*(*stream).codecpar;
        let descriptor = ffi::av_pix_fmt_desc_get(parameters.format);
        let ten_bit = !descriptor.is_null() && (*descriptor).comp[0].depth > 8;
        (*self.codec_context).extra_hw_frames = extra_hw_frames(PictureSize { width: parameters.width, height: parameters.height, ten_bit });
        // Frame threading adds latency and does nothing for hardware decoding; a stream that will
        // most likely decode in software gets FFmpeg's choice of slice threads. Not frame threads:
        // they would call `track_started_frame` from several threads.
        (*self.codec_context).thread_count = if likely_hardware(parameters.format) { 1 } else { 0 };
        (*self.codec_context).thread_type = FF_THREAD_SLICE;
        check(ffi::avcodec_open2(self.codec_context, codec, ptr::null_mut()), "avcodec_open2")?;

        self.packet = ffi::av_packet_alloc();
        if self.packet.is_null() {
            return Err("av_packet_alloc failed".to_owned());
        }
        Ok(())
    }

    /// Makes `frame_at` stop with a cancelled error while `flag` is set, once a request has run for
    /// `grace`. The grace lets short requests finish during a continuous scrub, where a newer one
    /// is always about to arrive and would otherwise cancel every frame.
    pub fn set_abort(&mut self, flag: Arc<AtomicBool>, grace: Duration) {
        self.abort = Some(flag);
        self.abort_grace = grace;
    }

    /// Makes a request stop at once while `closing` is set, and lets a newer request (the flag of
    /// [`Self::set_abort`]) stop it only while `clock` says a frame was published lately.
    pub fn set_abort_policy(&mut self, closing: Option<Arc<AtomicBool>>, clock: Option<Arc<PublishClock>>) {
        self.closing = closing;
        self.publish_clock = clock;
    }

    /// Makes [`Decoder::wait_idle`] queue a GPU wait on `queue` instead of blocking: work submitted
    /// to `queue` afterwards starts only once every decode submitted so far is done, while the CPU
    /// goes on decoding. Only for a queue that every later reader of the frames submits to.
    pub fn set_wait_queue(&mut self, queue: ID3D12CommandQueue) {
        self.wait_queue = Some(queue);
    }

    /// Lets the preview trade exact frames for speed while `playing` is set: when requests move more
    /// than a few source frames each (a fast clip), only keyframes are decoded and the frame shown
    /// is the last keyframe not after the time asked for. Once requests slow down or `playing` is
    /// cleared, the next request seeks and decodes the exact frame again. Never set for export.
    pub fn set_fast_preview(&mut self, playing: Arc<AtomicBool>) {
        self.fast_preview = Some(playing);
    }

    /// Switches between decoding keyframes only and every frame for a request of `target`.
    fn choose_mode(&mut self, target: i64) {
        let playing = self.fast_preview.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed));
        let step = self.last_request.map(|last| target.abs_diff(last));
        self.last_request = Some(target);
        let wanted = intra_wanted(self.intra, playing, step, self.frame_step);
        if wanted != self.intra {
            self.set_intra(wanted);
        }
    }

    fn set_intra(&mut self, intra: bool) {
        self.intra = intra;
        // SAFETY: the codec context is valid after open; skip_frame is read at each packet.
        unsafe { (*self.codec_context).skip_frame = if intra { ffi::AVDISCARD_NONKEY } else { ffi::AVDISCARD_DEFAULT } };
        if !intra {
            // The frames skipped meanwhile are references of what follows: only a seek to a
            // keyframe gives a correct picture again.
            self.seek_target = None;
        }
    }

    fn check_abort(&self) -> Result<(), String> {
        let flag = self.abort.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed));
        let closing = self.closing.as_ref().is_some_and(|closing| closing.load(Ordering::Relaxed));
        let recently_published = self.publish_clock.as_ref().is_none_or(|clock| clock.is_fresh());
        if should_abort(flag, closing, self.request_started.elapsed(), self.abort_grace, recently_published) {
            return Err(DECODE_CANCELLED.to_owned());
        }
        Ok(())
    }

    /// The stream timestamp of the source time `time`.
    fn target_pts(&self, time: Time) -> i64 {
        stream_pts(time.ticks(), self.time_base.num, self.time_base.den, self.start_pts)
    }

    /// The next frame in presentation order, or `None` at the end of the stream.
    fn next_frame(&mut self) -> Result<Option<DecodedFrame>, String> {
        // SAFETY: the contexts are valid after open; frame is freed on every error path.
        unsafe {
            let mut frame = ffi::av_frame_alloc();
            if frame.is_null() {
                return Err("av_frame_alloc failed".to_owned());
            }
            match self.receive_into(frame) {
                Ok(true) => {
                    let pts = if (*frame).best_effort_timestamp != ffi::NO_PTS { (*frame).best_effort_timestamp } else { (*frame).pts };
                    if pts == ffi::NO_PTS {
                        ffi::av_frame_free(&mut frame);
                        return Err("the decoded frame has neither a best-effort timestamp nor a pts; frames cannot be placed on the timeline".to_owned());
                    }
                    let format = match self.surface_format(frame) {
                        Ok(Some(format)) => format,
                        Ok(None) => match self.convert(frame) {
                            Ok((converted, format)) => {
                                ffi::av_frame_free(&mut frame);
                                frame = converted;
                                format
                            }
                            Err(message) => {
                                ffi::av_frame_free(&mut frame);
                                return Err(message);
                            }
                        },
                        Err(message) => {
                            ffi::av_frame_free(&mut frame);
                            return Err(message);
                        }
                    };
                    Ok(Some(DecodedFrame { frame, pts, format, turns: self.turns, aspect: self.proxy.as_ref().and_then(|proxy| proxy.display_aspect), origin: None }))
                }
                Ok(false) => {
                    ffi::av_frame_free(&mut frame);
                    Ok(None)
                }
                Err(message) => {
                    ffi::av_frame_free(&mut frame);
                    Err(message)
                }
            }
        }
    }

    /// The format of `frame` when the renderer can take it as it is, an NV12 or P010 D3D12
    /// surface; `None` when it must go through [`Self::convert`].
    ///
    /// # Safety
    /// `frame` must be a valid decoded frame.
    unsafe fn surface_format(&self, frame: *const ffi::AVFrame) -> Result<Option<PixelFormat>, String> {
        if (*frame).format != ffi::AV_PIX_FMT_D3D12 {
            return Ok(None);
        }
        // Frame cropping offsets a D3D12 frame cannot express: only right and bottom padding is
        // supported, as gpufx reads the top-left region. (Software frames come cropped.)
        let (crop_top, crop_left) = ((*frame).crop_top, (*frame).crop_left);
        if crop_top != 0 || crop_left != 0 {
            return Err(format!("the stream has a crop offset (top {crop_top}, left {crop_left}); only frames whose picture starts at the top-left corner are supported"));
        }
        let frames_context = (*(*frame).hw_frames_ctx).data as *const ffi::AVHWFramesContext;
        Ok(match (*frames_context).sw_format {
            ffi::AV_PIX_FMT_NV12 => Some(PixelFormat::Nv12),
            ffi::AV_PIX_FMT_P010LE => Some(PixelFormat::P010),
            _ => None,
        })
    }

    /// `frame` converted to NV12 or P010 and uploaded into a D3D12 surface: a new frame.
    ///
    /// # Safety
    /// `frame` must be a valid decoded frame.
    unsafe fn convert(&mut self, frame: *const ffi::AVFrame) -> Result<(*mut ffi::AVFrame, PixelFormat), String> {
        if self.converter.is_none() {
            self.converter = Some(software::FrameConverter::new((*self.codec_context).hw_device_ctx)?);
        }
        self.converter.as_mut().expect("made above").convert(frame)
    }

    fn decode_error(&self, what: &str, status: i32) -> String {
        decode_error(self.native_av1, what, status)
    }

    unsafe fn receive_into(&mut self, frame: *mut ffi::AVFrame) -> Result<bool, String> {
        loop {
            let status = ffi::avcodec_receive_frame(self.codec_context, frame);
            if status == 0 {
                return Ok(true);
            }
            if status == ffi::AVERROR_EOF {
                return Ok(false);
            }
            if status != ffi::AVERROR_EAGAIN {
                return Err(self.decode_error("avcodec_receive_frame", status));
            }
            self.feed_decoder()?;
        }
    }

    unsafe fn feed_decoder(&mut self) -> Result<(), String> {
        loop {
            let status = ffi::av_read_frame(self.format_context, self.packet);
            if status == ffi::AVERROR_EOF {
                if !self.draining {
                    self.draining = true;
                    check(ffi::avcodec_send_packet(self.codec_context, ptr::null()), "avcodec_send_packet(drain)")?;
                }
                return Ok(());
            }
            check(status, "av_read_frame")?;
            let is_video = (*self.packet).stream_index == self.stream_index;
            let sent = if is_video { ffi::avcodec_send_packet(self.codec_context, self.packet) } else { 0 };
            ffi::av_packet_unref(self.packet);
            if sent < 0 {
                return Err(self.decode_error("avcodec_send_packet", sent));
            }
            if is_video {
                return Ok(());
            }
        }
    }

    fn seek(&mut self, target: i64) -> Result<(), String> {
        // SAFETY: the contexts are valid after open.
        unsafe {
            check(ffi::av_seek_frame(self.format_context, self.stream_index, target, ffi::AVSEEK_FLAG_BACKWARD as i32), "av_seek_frame")?;
            ffi::avcodec_flush_buffers(self.codec_context);
        }
        self.draining = false;
        self.end_of_stream = false;
        self.held = None;
        self.lookahead = None;
        self.seek_target = Some(target);
        self.landing_pts = None;
        Ok(())
    }

    /// The timestamp of the keyframe a backward seek to `target` lands on, when the index knows it.
    /// The last entry does not count: an index still being built ends there and proves nothing.
    fn keyframe_before(&self, target: i64) -> Option<i64> {
        // SAFETY: the contexts are valid after open, stream_index names a stream of the file, and
        // the entry pointer is read before the index can change.
        unsafe {
            let stream = *(*self.format_context).streams.add(self.stream_index as usize);
            let count = ffi::avformat_index_get_entries_count(stream);
            let index = ffi::av_index_search_timestamp(stream, target, ffi::AVSEEK_FLAG_BACKWARD as i32);
            if index < 0 || index >= count - 1 {
                return None;
            }
            let entry = ffi::avformat_index_get_entry(stream, index);
            (!entry.is_null()).then(|| (*entry).timestamp)
        }
    }

    /// Decodes the next frame into `lookahead` when there is none, and returns its timestamp.
    fn fill_lookahead(&mut self) -> Result<Option<i64>, String> {
        if self.lookahead.is_none() && !self.end_of_stream {
            self.lookahead = self.next_frame()?;
            self.end_of_stream = self.lookahead.is_none();
        }
        Ok(self.lookahead.as_ref().map(|frame| frame.pts))
    }

    /// Seeks when `target` is far ahead. Afterwards the decoder is positioned as if it had decoded
    /// forward to just before `target`: a landing after `target` is retried further back.
    fn skip_ahead(&mut self, target: i64) -> Result<(), String> {
        let Some(origin) = self.held.as_ref().map(|held| held.pts) else { return Ok(()) };
        if self.end_of_stream {
            return Ok(());
        }
        let position = self.lookahead.as_ref().map_or(origin, |frame| frame.pts);
        let threshold = stream_pts(FORWARD_SEEK_SECONDS * engine::TICKS_PER_SECOND, self.time_base.num, self.time_base.den, 0);
        if !forward_seek_pays(position, target, threshold, self.min_forward_seek, || self.keyframe_before(target)) {
            return Ok(());
        }
        let mut point = target;
        let landing = loop {
            match self.seek(point) {
                // Nothing has changed yet, so decoding forward still works.
                Err(_) if point == target => return Ok(()),
                other => other?,
            }
            self.check_abort()?;
            let landing = self.fill_lookahead()?;
            match forward_retry_point(landing, target, point, origin, threshold) {
                Some(earlier) => point = earlier,
                None => break landing,
            }
        };
        if let Some(landing) = landing.filter(|landing| *landing <= position) {
            self.min_forward_seek = Some(self.min_forward_seek.unwrap_or(0).max(target - landing));
        }
        // A seek for target, so the first frame is not mistaken for the start of the source.
        self.seek_target = Some(target);
        Ok(())
    }

    /// Seeks for `target` with nothing to continue from, and decodes the first frame after the seek.
    /// A landing after `target` is retried further back, down to the start of the stream: with an
    /// open GOP, or a demuxer whose index is in decoding order, a backward seek can land on a
    /// keyframe shown after `target` while the frame shown at `target` comes before it.
    fn seek_back_to(&mut self, target: i64) -> Result<(), String> {
        let threshold = stream_pts(FORWARD_SEEK_SECONDS * engine::TICKS_PER_SECOND, self.time_base.num, self.time_base.den, 0);
        self.seek(target)?;
        let mut point = target;
        // The first decoding error: a landing that fails to decode (a demuxer seeking by time can
        // land on packets the decoder refuses) is retried further back like one after `target`,
        // and only when nothing earlier decodes does the seek fail, with this error.
        let mut failure: Option<String> = None;
        loop {
            self.check_abort()?;
            let landing = self.landing_or_failure(&mut failure)?;
            let Some(earlier) = forward_retry_point(landing, target, point, self.start_pts, threshold) else {
                if self.lookahead.is_none() && !self.end_of_stream {
                    return Err(failure.unwrap_or_else(|| format!("seeking to {target} decoded nothing")));
                }
                break;
            };
            if let Err(message) = self.seek(earlier) {
                // Taken as nothing to seek to before `point` (the index starts later than the
                // stream): its landing is the earliest frame there is.
                if cfg!(debug_assertions) {
                    eprintln!("decoder {}: seeking back to {earlier} for {target} failed ({message}); keeping the landing of {point}", self.path);
                }
                self.seek(point).map_err(|again| format!("{message}; seeking back to {point} afterwards failed: {again}"))?;
                self.check_abort()?;
                self.landing_or_failure(&mut failure)?;
                if self.lookahead.is_none() && !self.end_of_stream {
                    return Err(failure.unwrap_or_else(|| format!("seeking to {target} decoded nothing")));
                }
                break;
            }
            point = earlier;
        }
        // A seek for target, so a landing after it counts as the start of the source only when
        // nothing earlier was found.
        self.seek_target = Some(target);
        Ok(())
    }

    /// The first frame after a seek, as `fill_lookahead`; a decoding error other than a
    /// cancellation is kept in `failure` (the first one) and counts as no landing.
    fn landing_or_failure(&mut self, failure: &mut Option<String>) -> Result<Option<i64>, String> {
        match self.fill_lookahead() {
            Err(message) if !is_cancelled(&message) => {
                if cfg!(debug_assertions) {
                    eprintln!("decoder {}: the first frame after a seek failed to decode ({message}); seeking further back", self.path);
                }
                failure.get_or_insert(message);
                Ok(None)
            }
            other => other,
        }
    }

    /// Moves `held` to the frame shown at `target`: the last frame not after it.
    fn advance_to(&mut self, target: i64) -> Result<(), String> {
        loop {
            self.check_abort()?;
            self.fill_lookahead()?;
            match &self.lookahead {
                // The first frame after a seek is taken even if later than the target: the
                // source has nothing earlier (a time before the first frame holds that frame).
                Some(frame) if self.held.is_none() || frame.pts <= target => {
                    self.landing_pts.get_or_insert(frame.pts);
                    self.held = self.lookahead.take();
                }
                _ => return Ok(()),
            }
        }
    }

    /// Marks this file as the proxy `proxy` of another source: frames take the original's shape and
    /// times are those of the original. Call before the first frame.
    pub fn set_proxy(&mut self, proxy: crate::ProxyFile) {
        self.proxy = Some(proxy);
    }

    /// The file this decoder reads.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The step between two frames in stream time base units, from the stream's frame rate; `None`
    /// when unknown.
    pub fn frame_step_pts(&self) -> Option<i64> {
        Some(self.frame_step).filter(|step| *step > 0)
    }

    /// The frame shown at stream timestamp `target`: the last frame whose `pts` is not after it
    /// (the first frame for an earlier one). For finding neighbours of a frame by its `pts`.
    pub fn frame_at_pts(&mut self, target: i64) -> Result<DecodedFrame, String> {
        self.request_started = Instant::now();
        self.frame_at_target(target)
    }

    /// Goes through the frames before the one at `pts`, oldest first, handing each to `each`, and
    /// returns the timestamps of the last `count` of them. The window starts `count` frame steps
    /// (from the stream's frame rate) before `pts`, so it depends on the stream and `pts` alone;
    /// none without a frame rate.
    pub fn frames_before(&mut self, pts: i64, count: usize, mut each: impl FnMut(&mut DecodedFrame) -> Result<(), String>) -> Result<Vec<i64>, String> {
        let Some(step) = self.frame_step_pts().filter(|_| count > 0) else { return Ok(Vec::new()) };
        self.request_started = Instant::now();
        let start = pts.saturating_sub(step.saturating_mul(count as i64)).saturating_add(step / 2);
        let mut frame = self.frame_at_target(start)?;
        let mut seen = std::collections::VecDeque::with_capacity(count + 1);
        while frame.pts < pts {
            each(&mut frame)?;
            seen.push_back(frame.pts);
            if seen.len() > count {
                seen.pop_front();
            }
            self.fill_lookahead()?;
            let Some(next) = self.lookahead.as_ref().map(|next| next.pts) else { break };
            drop(frame);
            frame = self.frame_at_target(next)?;
        }
        Ok(seen.into())
    }

    fn frame_at_inner(&mut self, time: Time) -> Result<DecodedFrame, String> {
        self.request_started = Instant::now();
        let time = self.proxy.as_ref().and_then(|proxy| proxy.timing).map_or(time, |timing| timing.proxy_time(time));
        let target = self.target_pts(time);
        self.choose_mode(target);
        match self.frame_at_target(target) {
            // A stream whose keyframes the codec does not recognise gives nothing in that mode:
            // decode every frame instead.
            Err(message) if self.intra && self.held.is_none() && !is_cancelled(&message) => {
                self.set_intra(false);
                self.frame_at_target(target)
            }
            other => other,
        }
    }

    fn frame_at_target(&mut self, target: i64) -> Result<DecodedFrame, String> {
        let cannot_continue = match (&self.held, self.seek_target) {
            (_, None) => true,
            // A held frame later than the target is fine only when it is the first frame after
            // the seek and the target has not moved before that seek: the source starts there.
            (Some(held), Some(seek_target)) => held.pts > target && !(target >= seek_target && self.landing_pts == Some(held.pts)),
            (None, Some(_)) => false,
        };
        let moved = if cannot_continue { self.seek_back_to(target) } else { self.skip_ahead(target) };
        let moved = moved.and_then(|()| self.advance_to(target));
        // Nothing held after a seek, interrupted or not: the next request must seek again, not
        // continue from a landing that was meant for another target.
        self.seek_target = seek_target_after_attempt(self.held.is_none(), self.seek_target);
        moved?;
        let held = self.held.as_ref().ok_or("no frame could be decoded")?;
        held.reference()
    }
}

impl Decoder for SequentialDecoder {
    type Frame = DecodedFrame;

    fn frame_at(&mut self, time: Time) -> Result<DecodedFrame, RenderError> {
        let path = self.path.clone();
        self.frame_at_inner(time).map_err(|e| RenderError(format!("{path}: {e}")))
    }

    /// Blocks until every decode submitted so far is done. FFmpeg returns from a decode without
    /// waiting for it and keeps reference frames in VIDEO_DECODE_READ meanwhile, so with B-frames
    /// a frame may still be referenced after it is output. A queue finishes in order, so the
    /// newest decode's fence covers the earlier ones.
    ///
    /// With a queue from [`Self::set_wait_queue`] the wait happens on the GPU: the queue holds the
    /// work submitted to it afterwards (the mix) until that fence value is reached, so a decode
    /// still reading the frame as a reference never overlaps the mix, and the CPU does not stall.
    fn wait_idle(&mut self) -> Result<(), RenderError> {
        let latest = *self.latest_started;
        if latest.is_null() {
            return Ok(());
        }
        // SAFETY: latest is the frame reference held by self; D3D12 frames carry their descriptor in data[0].
        let sync = unsafe { &(*((*latest).data[0] as *const ffi::AVD3D12VAFrame)).sync_ctx };
        let raw = sync.fence.cast::<c_void>();
        // SAFETY: raw is a live ID3D12Fence held by the frame.
        let fence = unsafe { ID3D12Fence::from_raw_borrowed(&raw) }.ok_or("the frame has no fence")?;
        if let Some(queue) = &self.wait_queue {
            // SAFETY: fence and queue are live objects of the same device; a queued Wait keeps its
            // own reference to the fence, and the fence is signalled by FFmpeg's decode queue.
            return unsafe { queue.Wait(fence, sync.fence_value) }.map_err(|e| RenderError(format!("queueing the decoder idle wait failed: {e}")));
        }
        // SAFETY: a null event makes SetEventOnCompletion block until the value is reached.
        unsafe { fence.SetEventOnCompletion(sync.fence_value, HANDLE::default()) }.map_err(|e| RenderError(format!("decoder idle wait failed: {e}")))
    }
}

impl Drop for SequentialDecoder {
    fn drop(&mut self) {
        self.held = None;
        self.lookahead = None;
        self.converter = None;
        // SAFETY: each pointer is null or owned by self, and these calls accept null.
        unsafe {
            ffi::av_frame_free(&mut *self.latest_started);
            ffi::av_packet_free(&mut self.packet);
            ffi::avcodec_free_context(&mut self.codec_context);
            ffi::avformat_close_input(&mut self.format_context);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THRESHOLD: i64 = 2000;

    #[test]
    fn d3d12_is_chosen_when_offered_and_software_otherwise() {
        let hardware = |format| format == ffi::AV_PIX_FMT_D3D12 || format == 1000;
        assert_eq!(pick_format(&[1000, ffi::AV_PIX_FMT_D3D12, ffi::AV_PIX_FMT_YUV420P], hardware), ffi::AV_PIX_FMT_D3D12);
        // H.264 4:2:2 offers no hardware format: before, nothing was chosen and decoding failed.
        assert_eq!(pick_format(&[ffi::AV_PIX_FMT_YUV422P10LE], hardware), ffi::AV_PIX_FMT_YUV422P10LE);
        assert_eq!(pick_format(&[1000, ffi::AV_PIX_FMT_YUV444P], hardware), ffi::AV_PIX_FMT_YUV444P);
        assert_eq!(pick_format(&[1000], hardware), ffi::AV_PIX_FMT_NONE);
    }

    #[test]
    fn only_420_streams_are_expected_to_decode_in_hardware() {
        assert!(likely_hardware(ffi::AV_PIX_FMT_YUV420P) && likely_hardware(ffi::AV_PIX_FMT_YUV420P10LE));
        assert!(!likely_hardware(ffi::AV_PIX_FMT_YUV422P10LE) && !likely_hardware(ffi::AV_PIX_FMT_YUV444P));
    }

    #[test]
    fn av1_without_a_gpu_decoder_says_so() {
        assert!(decode_error(true, "avcodec_send_packet", AVERROR_ENOSYS).starts_with("this GPU cannot decode AV1"));
        assert!(!decode_error(false, "avcodec_send_packet", AVERROR_ENOSYS).contains("AV1"), "other codecs keep the plain message");
        assert!(!decode_error(true, "avcodec_send_packet", -22).contains("AV1"), "other AV1 errors keep the plain message");
    }

    #[test]
    fn a_newer_request_stops_a_decode_only_after_the_grace() {
        let grace = Duration::from_millis(100);
        assert!(!should_abort(false, false, Duration::from_secs(9), grace, true));
        assert!(!should_abort(true, false, Duration::from_millis(99), grace, true));
        assert!(should_abort(true, false, Duration::from_millis(100), grace, true));
    }

    #[test]
    fn a_newer_request_does_not_stop_a_decode_while_nothing_was_published_lately() {
        let grace = Duration::from_millis(100);
        // Dragging back on a long-GOP clip: every request is cancelled at the grace and the screen
        // never changes, unless a request that has run past the grace is left to finish.
        assert!(!should_abort(true, false, Duration::from_secs(9), grace, false));
        assert!(should_abort(true, false, Duration::from_secs(9), grace, true));
    }

    #[test]
    fn closing_stops_a_decode_at_once_whatever_was_published() {
        let grace = Duration::from_millis(100);
        assert!(should_abort(false, true, Duration::ZERO, grace, false));
        assert!(should_abort(true, true, Duration::from_millis(1), grace, false));
        assert!(should_abort(false, true, Duration::ZERO, grace, true));
    }

    #[test]
    fn a_request_with_nothing_newer_and_not_closing_is_never_stopped() {
        assert!(!should_abort(false, false, Duration::from_secs(60), Duration::ZERO, true));
        assert!(!should_abort(false, false, Duration::from_secs(60), Duration::ZERO, false));
    }

    #[test]
    fn a_seek_that_decoded_nothing_forgets_its_target() {
        assert_eq!(seek_target_after_attempt(true, Some(5000)), None, "the next request must seek again");
        assert_eq!(seek_target_after_attempt(true, None), None);
        assert_eq!(seek_target_after_attempt(false, Some(5000)), Some(5000), "a held frame keeps decoding forward");
        assert_eq!(seek_target_after_attempt(false, None), None);
    }

    #[test]
    fn a_far_target_seeks_when_the_index_says_it_lands_ahead_even_after_a_landing_behind() {
        // An earlier far landing set min_distance; a later keyframe the index knows to be ahead wins.
        assert!(pays(5000, 8000, Some(5001), Some(3000)));
        assert!(!pays(5000, 8000, Some(5000), Some(1)), "the index says behind: no seek");
        assert!(!pays(5000, 8000, None, Some(3000)), "no index, so the learned distance decides");
    }

    #[test]
    fn keyframes_only_while_playing_requests_that_skip_many_frames() {
        assert!(intra_wanted(false, true, Some(10 * 3000), 3000), "10x");
        assert!(!intra_wanted(false, true, Some(2 * 3000), 3000), "2x decodes every frame");
        assert!(!intra_wanted(true, false, Some(10 * 3000), 3000), "paused or exporting: exact frames");
        assert!(!intra_wanted(true, true, Some(3000), 3000), "slowing down leaves the mode");
        assert!(intra_wanted(true, true, Some(4 * 3000), 3000), "between the limits the mode stays");
        assert!(!intra_wanted(false, true, Some(4 * 3000), 3000), "between the limits the mode stays");
        assert!(intra_wanted(true, true, None, 3000), "a first request keeps the mode");
        assert!(!intra_wanted(false, true, Some(i64::MAX as u64), 0), "no frame rate, no guess");
    }

    #[test]
    fn a_speed_ramp_switches_the_mode_by_each_step() {
        // A ramp from 0.5x up to 8x and down again, frame by frame; a freeze frame steps 0.
        let steps = [0.5, 1.0, 2.0, 3.5, 5.0, 8.0, 8.0, 4.5, 3.5, 2.0, 1.0, 0.0, 0.0];
        let mut intra = false;
        let modes: Vec<bool> = steps.iter().map(|speed| { intra = intra_wanted(intra, true, Some((speed * 3000.0) as u64), 3000); intra }).collect();
        assert_eq!(modes, [false, false, false, false, true, true, true, true, true, false, false, false, false]);
    }

    #[test]
    fn a_cancellation_is_recognised_under_added_context() {
        assert!(is_cancelled(&format!("frame 3, track 0: c:/a.mp4: {DECODE_CANCELLED}")));
        assert!(!is_cancelled("frame 3: avcodec_receive_frame failed"));
    }

    fn pays(position: i64, target: i64, keyframe: Option<i64>, min_distance: Option<i64>) -> bool {
        forward_seek_pays(position, target, THRESHOLD, min_distance, || keyframe)
    }

    #[test]
    fn a_near_target_is_decoded_through() {
        assert!(!pays(1000, 1000 + THRESHOLD, Some(2500), None), "exactly the threshold is near");
        assert!(!pays(1000, 500, None, None), "a backward target is not a forward seek");
    }

    #[test]
    fn a_far_target_seeks() {
        assert!(pays(1000, 1000 + THRESHOLD + 1, Some(2500), None));
        assert!(pays(1000, 3_600_000, None, None), "no index: try it");
    }

    #[test]
    fn a_keyframe_behind_the_position_is_not_worth_seeking_to() {
        // A keyframe interval longer than the threshold: the seek would redo decoded frames.
        assert!(!pays(5000, 8000, Some(5000), None));
        assert!(!pays(5000, 8000, Some(1000), None));
        assert!(pays(5000, 8000, Some(5001), None));
    }

    #[test]
    fn a_jump_as_short_as_one_that_landed_behind_does_not_seek_again() {
        assert!(!pays(5000, 8000, None, Some(3000)));
        assert!(pays(5000, 8001, None, Some(3000)), "a longer jump may reach the next keyframe");
    }

    #[test]
    fn a_landing_not_after_the_target_is_accepted() {
        assert_eq!(forward_retry_point(Some(9000), 10_000, 10_000, 1000, THRESHOLD), None);
        assert_eq!(forward_retry_point(Some(10_000), 10_000, 10_000, 1000, THRESHOLD), None);
    }

    #[test]
    fn a_landing_after_the_target_is_retried_further_back() {
        let first = forward_retry_point(Some(10_500), 10_000, 10_000, 1000, THRESHOLD).expect("retry");
        assert!(first < 10_000 && first >= 1000, "{first}");
        let second = forward_retry_point(Some(10_500), 10_000, first, 1000, THRESHOLD).expect("retry");
        assert!(second < first, "each retry goes further back: {first} then {second}");
    }

    #[test]
    fn a_retry_stops_at_the_held_frame() {
        assert_eq!(forward_retry_point(Some(10_500), 10_000, 9800, 9500, THRESHOLD), Some(9500));
        assert_eq!(forward_retry_point(Some(10_500), 10_000, 9500, 9500, THRESHOLD), None, "nothing earlier to try");
    }

    #[test]
    fn a_seek_from_nothing_retries_down_to_the_start_of_the_stream() {
        // origin is the stream's start_pts and the target may lie before it.
        let start = 1000;
        assert_eq!(forward_retry_point(Some(1500), 900, 900, start, THRESHOLD), None, "no point before the start");
        let mut point = 10_000;
        let mut points = vec![point];
        while let Some(earlier) = forward_retry_point(Some(10_500), 10_000, point, start, THRESHOLD) {
            assert!(earlier < point, "each retry goes strictly further back: {points:?} then {earlier}");
            assert!(earlier >= start, "never before the start: {earlier}");
            point = earlier;
            points.push(point);
        }
        assert_eq!(point, start, "the retries end at the start: {points:?}");
    }

    #[test]
    fn a_seek_that_decodes_nothing_is_retried_from_the_held_frame() {
        assert!(forward_retry_point(None, 10_000, 10_000, 1000, THRESHOLD).is_some());
        assert_eq!(forward_retry_point(None, 10_000, 1000, 1000, THRESHOLD), None);
    }

    #[test]
    fn rounds_to_the_nearest_unit_of_a_rounded_time_base() {
        // 29.97 fps in a 1/1000 time base: frame 2 is at 66.73 ms and stored as 67.
        assert_eq!(stream_pts(2 * 3003, 1, 1000, 0), 67);
        assert_eq!(stream_pts(3003, 1, 1000, 0), 33);
        assert_eq!(stream_pts(0, 1, 1000, 0), 0);
    }

    #[test]
    fn an_exact_time_base_keeps_its_timestamps() {
        // 30 fps in the 1/15360 time base of MP4: one frame is 512 units.
        assert_eq!(stream_pts(3000, 1, 15360, 0), 512);
        assert_eq!(stream_pts(3000 * 45, 1, 15360, 0), 512 * 45);
    }

    #[test]
    fn adds_the_start_pts_and_handles_negative_times() {
        assert_eq!(stream_pts(3000, 1, 15360, 1024), 1536);
        assert_eq!(stream_pts(-3000, 1, 15360, 0), -512);
    }
}
