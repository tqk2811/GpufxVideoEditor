//! What a media file holds, read through libavformat alone: no GPU is used. `avformat_find_stream_info`
//! may open a decoder briefly to read the stream parameters.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use engine::{Time, TICKS_PER_SECOND};

use crate::ffi::{self, check};

/// `AV_TIME_BASE`, the unit of the container duration.
const CONTAINER_TICKS_PER_SECOND: i32 = 1_000_000;

/// The streams of a file an editor can use, and how long each one runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaProbe {
    pub has_video: bool,
    pub has_audio: bool,
    /// `None` when there is no video stream or neither it nor the container states a length.
    pub video_duration: Option<Time>,
    /// `None` when there is no audio stream or neither it nor the container states a length.
    pub audio_duration: Option<Time>,
    /// Why a video stream the file has cannot be used, when it cannot (`has_video` is false then).
    pub video_problem: Option<String>,
    /// Why an audio stream the file has cannot be used, when it cannot (`has_audio` is false then).
    pub audio_problem: Option<String>,
}

struct Input(*mut ffi::AVFormatContext);

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: the pointer is null or owned by self, and this call accepts null.
        unsafe { ffi::avformat_close_input(&mut self.0) };
    }
}

/// `duration` in `time_base` units as ticks, rounded to the nearest. `None` when the time base is not
/// positive or the result is not in `1..=i64::MAX`: such a length is unknown, not a wrapped number.
fn rational_to_ticks(duration: i64, time_base: ffi::AVRational) -> Option<Time> {
    if time_base.den <= 0 {
        return None;
    }
    let numerator = i128::from(duration) * i128::from(TICKS_PER_SECOND) * i128::from(time_base.num);
    let denominator = i128::from(time_base.den);
    let ticks = (2 * numerator + denominator).div_euclid(2 * denominator);
    i64::try_from(ticks).ok().filter(|ticks| *ticks >= 1).map(Time::from_ticks)
}

/// One stream kind of an opened input.
struct Found {
    duration: Option<Time>,
}

/// The best stream of `kind`, or why there is none that can be used; `None` when the file has none.
unsafe fn find_stream(input: &Input, kind: ffi::AVMediaType, label: &str, container: Option<Time>) -> Result<Option<Found>, String> {
    let mut codec: *const ffi::AVCodec = ptr::null();
    let index = ffi::av_find_best_stream(input.0, kind, -1, -1, &mut codec, 0);
    if index == ffi::AVERROR_STREAM_NOT_FOUND {
        return Ok(None);
    }
    if index == ffi::AVERROR_DECODER_NOT_FOUND {
        let stream = ffi::av_find_best_stream(input.0, kind, -1, -1, ptr::null_mut(), 0);
        if stream < 0 {
            return Err(format!("no decoder for its {label} stream"));
        }
        let parameters = (**(*input.0).streams.add(stream as usize)).codecpar;
        let name = CStr::from_ptr(ffi::avcodec_get_name((*parameters).codec_id)).to_string_lossy();
        return Err(format!("no decoder for its {label} codec {name}"));
    }
    check(index, "av_find_best_stream")?;
    let stream = *(*input.0).streams.add(index as usize);
    if (*stream).disposition & ffi::AV_DISPOSITION_ATTACHED_PIC != 0 {
        return Ok(None);
    }
    let stated = if (*stream).duration != ffi::NO_PTS && (*stream).duration > 0 { rational_to_ticks((*stream).duration, (*stream).time_base) } else { None };
    Ok(Some(Found { duration: stated.or(container) }))
}

/// Reads which streams `path` has and how long they run. A file with no usable video or audio is
/// an error that says why.
pub fn probe_media(path: &Path) -> Result<MediaProbe, String> {
    if engine::is_image_source(&path.to_string_lossy()) {
        crate::still::still_dimensions(path)?;
        return Ok(MediaProbe { has_video: true, has_audio: false, video_duration: None, audio_duration: None, video_problem: None, audio_problem: None });
    }
    let shown = path.display();
    let text = path.to_str().ok_or_else(|| format!("{shown}: the path is not valid UTF-8"))?;
    let c_path = CString::new(text).map_err(|_| format!("{shown}: the path contains NUL"))?;
    let c_path: &CStr = &c_path;
    let mut input = Input(ptr::null_mut());
    // SAFETY: Drop releases the context either way; it is valid once open_input succeeds.
    unsafe {
        check(ffi::avformat_open_input(&mut input.0, c_path.as_ptr(), ptr::null(), ptr::null_mut()), "avformat_open_input").map_err(|e| format!("{shown}: {e}"))?;
        check(ffi::avformat_find_stream_info(input.0, ptr::null_mut()), "avformat_find_stream_info").map_err(|e| format!("{shown}: {e}"))?;
        let stated = (*input.0).duration;
        let container = if stated != ffi::NO_PTS && stated > 0 { rational_to_ticks(stated, ffi::AVRational { num: 1, den: CONTAINER_TICKS_PER_SECOND }) } else { None };
        let video = find_stream(&input, ffi::AVMEDIA_TYPE_VIDEO, "video", container);
        let audio = find_stream(&input, ffi::AVMEDIA_TYPE_AUDIO, "audio", container);
        let (video, audio) = match (video, audio) {
            (Err(video), Err(audio)) => return Err(format!("{shown}: {video}, and {audio}")),
            (Err(reason), Ok(None)) | (Ok(None), Err(reason)) => return Err(format!("{shown}: {reason}")),
            (video, audio) => (video, audio),
        };
        let (video_problem, audio_problem) = (video.as_ref().err().cloned(), audio.as_ref().err().cloned());
        let (video, audio) = (video.ok().flatten(), audio.ok().flatten());
        if video.is_none() && audio.is_none() {
            return Err(format!("{shown}: it has no video or audio stream"));
        }
        Ok(MediaProbe {
            has_video: video.is_some(),
            has_audio: audio.is_some(),
            video_duration: video.and_then(|found| found.duration),
            audio_duration: audio.and_then(|found| found.duration),
            video_problem,
            audio_problem,
        })
    }
}

/// The picture of a video file as the editor shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoFormat {
    /// Width in pixels once the sample aspect ratio and the turn of the stream are applied.
    pub width: u32,
    /// Height in pixels once the turn of the stream is applied.
    pub height: u32,
    /// Width over height as shown, unrounded: the sample aspect ratio and the turn applied, the
    /// rule of [`crate::DecodedFrame::display_aspect`].
    pub aspect: f64,
    /// The frame rate as frames per second `(num, den)`: the average rate, or the stream's base
    /// rate (`r_frame_rate`) when the average is not stated (`0/0`). `None` when neither is.
    pub rate: Option<(i32, i32)>,
    /// Whether the average and base rates agree, so the frames are evenly spaced at `rate`. A
    /// variable-rate file has a base rate above its average.
    pub constant_rate: bool,
    /// The time base of the video stream, as `num / den` seconds.
    pub time_base: (i32, i32),
    /// One frame of `rate`, rounded down to whole ticks, so frames sampled at this step never skip
    /// a frame of the source.
    pub frame_duration: Option<Time>,
}

fn valid_rate(rate: ffi::AVRational) -> Option<(i32, i32)> {
    (rate.num > 0 && rate.den > 0).then_some((rate.num, rate.den))
}

/// One frame at `num/den` frames per second in whole ticks, rounded down; `None` below one tick.
pub fn frame_ticks_floor(num: i32, den: i32) -> Option<Time> {
    (num > 0 && den > 0).then(|| i64::from(den) * TICKS_PER_SECOND / i64::from(num)).filter(|ticks| *ticks > 0).map(Time::from_ticks)
}

/// Reads the size and frame rate of the best video stream of `path`.
pub fn probe_video_format(path: &Path) -> Result<VideoFormat, String> {
    let shown = path.display();
    let text = path.to_str().ok_or_else(|| format!("{shown}: the path is not valid UTF-8"))?;
    let c_path = CString::new(text).map_err(|_| format!("{shown}: the path contains NUL"))?;
    let mut input = Input(ptr::null_mut());
    // SAFETY: Drop releases the context either way; it is valid once open_input succeeds, and the
    // stream index comes from av_find_best_stream.
    unsafe {
        check(ffi::avformat_open_input(&mut input.0, c_path.as_ptr(), ptr::null(), ptr::null_mut()), "avformat_open_input").map_err(|e| format!("{shown}: {e}"))?;
        check(ffi::avformat_find_stream_info(input.0, ptr::null_mut()), "avformat_find_stream_info").map_err(|e| format!("{shown}: {e}"))?;
        let index = check(ffi::av_find_best_stream(input.0, ffi::AVMEDIA_TYPE_VIDEO, -1, -1, ptr::null_mut(), 0), "av_find_best_stream").map_err(|e| format!("{shown}: {e}"))?;
        let stream = *(*input.0).streams.add(index as usize);
        let parameters = (*stream).codecpar;
        let (stored_width, stored_height) = ((*parameters).width, (*parameters).height);
        if stored_width <= 0 || stored_height <= 0 {
            return Err(format!("{shown}: the video stream states no size"));
        }
        let stored_aspect = ffi::display_aspect(stored_width, stored_height, (*parameters).sample_aspect_ratio);
        let width = (stored_aspect * f64::from(stored_height)).round().max(1.0) as u32;
        let turns = crate::orientation::stream_turns(stream);
        let (width, height) = crate::orientation::turned_size(width, stored_height as u32, turns);
        let aspect = if turns % 2 == 1 { 1.0 / stored_aspect } else { stored_aspect };
        let (average, base) = (valid_rate((*stream).avg_frame_rate), valid_rate((*stream).r_frame_rate));
        let rate = average.or(base);
        // Rates compare as fractions: 30000/1001 and 60000/2002 are one rate.
        let constant_rate = matches!((average, base), (Some((an, ad)), Some((bn, bd))) if i64::from(an) * i64::from(bd) == i64::from(bn) * i64::from(ad));
        let frame_duration = rate.and_then(|(num, den)| frame_ticks_floor(num, den));
        let time_base = ((*stream).time_base.num, (*stream).time_base.den);
        Ok(VideoFormat { width, height, aspect, rate, constant_rate, time_base, frame_duration })
    }
}

/// The longest stretch between two keyframes among `packets` (decode order: the time in ticks
/// and whether it is a keyframe), reading until `within` past the first keyframe. A stretch the
/// read stops in counts as far as it got, since the GOP is at least that long; the stretch the
/// file ends in does not, since a short file's tail is not a GOP. `None` without two keyframes
/// and without reaching `within`.
fn longest_keyframe_gap(packets: impl IntoIterator<Item = (i64, bool)>, within: Time) -> Option<Time> {
    let (mut first, mut last_key, mut longest) = (None::<i64>, None::<i64>, None::<i64>);
    for (time, key) in packets {
        if key {
            if let Some(previous) = last_key {
                longest = Some(longest.unwrap_or(0).max(time - previous));
            }
            last_key = Some(time);
            first.get_or_insert(time);
        }
        if let (Some(first), Some(last)) = (first, last_key) {
            if time - first >= within.ticks() {
                longest = Some(longest.unwrap_or(0).max(time - last));
                break;
            }
        }
    }
    longest.map(Time::from_ticks)
}

/// Tells libavformat to stop while the flag `opaque` points at is set.
unsafe extern "C" fn interrupted(opaque: *mut core::ffi::c_void) -> core::ffi::c_int {
    // SAFETY: `opaque` is the flag of `probe_keyframe_gap`, alive while the input is open.
    i32::from(unsafe { (*opaque.cast::<AtomicBool>()).load(Ordering::Relaxed) })
}

/// The longest distance between keyframes of the best video stream of `path`, read from the
/// packets of its first `within` (after the first keyframe; see [`longest_keyframe_gap`]). Reads
/// packets only, no frame is decoded. `None` when the start of the file does not tell. Setting
/// `cancel` stops it, at once even inside a slow read, with an error.
pub fn probe_keyframe_gap(path: &Path, within: Time, cancel: &AtomicBool) -> Result<Option<Time>, String> {
    /// A file whose packets carry no usable time is not read on forever.
    const MOST_PACKETS: usize = 20_000;
    let shown = path.display();
    let text = path.to_str().ok_or_else(|| format!("{shown}: the path is not valid UTF-8"))?;
    let c_path = CString::new(text).map_err(|_| format!("{shown}: the path contains NUL"))?;
    let mut input = Input(ptr::null_mut());
    // SAFETY: Drop releases the context either way; it is valid once open_input succeeds. The
    // packet is freed on every path, and its fields are read between a read and its unref. The
    // interrupt flag outlives the input, which is closed before this returns.
    unsafe {
        input.0 = ffi::avformat_alloc_context();
        if input.0.is_null() {
            return Err("avformat_alloc_context failed".to_owned());
        }
        (*input.0).interrupt_callback = ffi::AVIOInterruptCB { callback: Some(interrupted), opaque: ptr::from_ref(cancel).cast_mut().cast() };
        check(ffi::avformat_open_input(&mut input.0, c_path.as_ptr(), ptr::null(), ptr::null_mut()), "avformat_open_input").map_err(|e| format!("{shown}: {e}"))?;
        check(ffi::avformat_find_stream_info(input.0, ptr::null_mut()), "avformat_find_stream_info").map_err(|e| format!("{shown}: {e}"))?;
        let index = check(ffi::av_find_best_stream(input.0, ffi::AVMEDIA_TYPE_VIDEO, -1, -1, ptr::null_mut(), 0), "av_find_best_stream").map_err(|e| format!("{shown}: {e}"))?;
        let time_base = (**(*input.0).streams.add(index as usize)).time_base;
        if time_base.num <= 0 || time_base.den <= 0 {
            return Ok(None);
        }
        let mut packet = ffi::av_packet_alloc();
        if packet.is_null() {
            return Err("av_packet_alloc failed".to_owned());
        }
        let mut packets = Vec::new();
        let mut first_key = None;
        let mut read = 0;
        while read < MOST_PACKETS && ffi::av_read_frame(input.0, packet) >= 0 {
            read += 1;
            let mut done = false;
            if (*packet).stream_index == index {
                let stamp = if (*packet).dts != ffi::NO_PTS { (*packet).dts } else { (*packet).pts };
                if stamp != ffi::NO_PTS {
                    let ticks = (i128::from(stamp) * i128::from(TICKS_PER_SECOND) * i128::from(time_base.num) / i128::from(time_base.den)) as i64;
                    let key = (*packet).flags & AV_PKT_FLAG_KEY != 0;
                    if key {
                        first_key.get_or_insert(ticks);
                    }
                    packets.push((ticks, key));
                    done = first_key.is_some_and(|first| ticks - first >= within.ticks());
                }
            }
            ffi::av_packet_unref(packet);
            if done {
                break;
            }
        }
        ffi::av_packet_free(&mut packet);
        if cancel.load(Ordering::Relaxed) {
            return Err(format!("{shown}: reading the keyframes was cancelled"));
        }
        Ok(longest_keyframe_gap(packets, within))
    }
}

/// `AV_PKT_FLAG_KEY`: the packet holds a keyframe.
const AV_PKT_FLAG_KEY: i32 = 0x0001;

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of the 30 fps clips below.
    const FRAME: i64 = TICKS_PER_SECOND / 30;

    fn clip(name: &str, arguments: &[&str]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-probe-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the scratch directory");
        let path = dir.join(name);
        let tool = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/ffmpeg/bin/ffmpeg.exe");
        let status = std::process::Command::new(tool).args(["-hide_banner", "-y", "-v", "error"]).args(arguments).arg(&path).status().expect("ffmpeg runs");
        assert!(status.success(), "generating {name} failed");
        path
    }

    fn scratch_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gpufx-probe-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the scratch directory");
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write the file");
        path
    }

    fn assert_within_a_frame(actual: Option<Time>, seconds: i64) {
        let actual = actual.expect("a stated length").ticks();
        assert!((actual - seconds * TICKS_PER_SECOND).abs() <= FRAME, "{actual} ticks is not {seconds} s");
    }

    fn base(num: i32, den: i32) -> ffi::AVRational {
        ffi::AVRational { num, den }
    }

    #[test]
    fn a_zero_or_negative_time_base_is_unknown_and_does_not_panic() {
        assert_eq!(rational_to_ticks(5, base(1, 0)), None);
        assert_eq!(rational_to_ticks(5, base(1, -3)), None);
    }

    #[test]
    fn a_length_that_does_not_fit_is_unknown_instead_of_wrapping() {
        assert_eq!(rational_to_ticks(i64::MAX, base(1, 1)), None);
        assert_eq!(rational_to_ticks(1, base(-1, 1)), None, "a negative length is unknown");
        assert_eq!(rational_to_ticks(1, base(0, 1)), None, "a zero length is unknown");
    }

    #[test]
    fn a_length_in_range_converts_and_rounds_to_the_nearest_tick() {
        assert_eq!(rational_to_ticks(3, base(1, 1)), Some(Time::from_ticks(3 * TICKS_PER_SECOND)));
        assert_eq!(rational_to_ticks(1_500_000, base(1, 1_000_000)), Some(Time::from_ticks(TICKS_PER_SECOND * 3 / 2)));
    }

    #[test]
    fn the_video_format_applies_the_sample_aspect_ratio_and_reads_the_frame_rate() {
        let path = clip("format.mp4", &["-f", "lavfi", "-i", "color=c=gray:s=64x48:r=25:d=1", "-vf", "setsar=2", "-c:v", "mpeg4"]);
        let format = probe_video_format(&path).expect("probe");
        assert_eq!((format.width, format.height), (128, 48), "square pixels");
        assert!((format.aspect - 128.0 / 48.0).abs() < 1e-9);
        assert_eq!(format.frame_duration, Some(Time::from_ticks(TICKS_PER_SECOND / 25)));
        assert_eq!(format.rate, Some((25, 1)));
        assert!(format.constant_rate);
        let sound = clip("format-sound.m4a", &["-f", "lavfi", "-i", "sine=f=440:d=1", "-c:a", "aac"]);
        assert!(probe_video_format(&sound).is_err(), "no video stream");
    }

    #[test]
    fn an_odd_frame_rate_rounds_its_frame_down_and_a_turned_video_swaps_its_shape() {
        assert_eq!(frame_ticks_floor(24000, 1001), Some(Time::from_ticks(3753)), "3753.75 ticks, down");
        assert_eq!(frame_ticks_floor(30000, 1001), Some(Time::from_ticks(3003)));
        assert_eq!(frame_ticks_floor(0, 0), None);
        let stored = clip("format-stored.mp4", &["-f", "lavfi", "-i", "color=c=gray:s=64x48:r=24000/1001:d=1", "-c:v", "mpeg4"]);
        let path = clip("format-turned.mp4", &["-display_rotation", "90", "-i", &stored.to_string_lossy(), "-c", "copy"]);
        let format = probe_video_format(&path).expect("probe");
        assert_eq!((format.width, format.height), (48, 64), "upright");
        assert!((format.aspect - 48.0 / 64.0).abs() < 1e-9, "{}", format.aspect);
        assert_eq!(format.rate, Some((24000, 1001)));
        assert_eq!(format.frame_duration, Some(Time::from_ticks(3753)));
    }

    #[test]
    fn the_keyframe_gap_is_the_longest_stretch_read_and_ignores_the_tail_of_the_file() {
        let second = TICKS_PER_SECOND;
        let within = Time::from_ticks(5 * second);
        let every = |step: i64, count: i64, gop: i64| (0..count).map(move |i| (i * step, i % gop == 0));
        assert_eq!(longest_keyframe_gap(every(second / 30, 300, 30), within), Some(Time::from_ticks(second)), "a keyframe a second");
        assert_eq!(longest_keyframe_gap(every(second / 30, 300, 250), within), Some(Time::from_ticks(5 * second)), "no second keyframe within 5 s: at least that long");
        assert_eq!(longest_keyframe_gap(every(second / 30, 45, 30), within), Some(Time::from_ticks(second)), "the stretch the file ends in does not count");
        assert_eq!(longest_keyframe_gap(every(second / 30, 20, 250), within), None, "a short file with one keyframe tells nothing");
        assert_eq!(longest_keyframe_gap([(0, false), (10, true), (20, false), (40, true)], within), Some(Time::from_ticks(30)), "packets before the first keyframe do not count");
    }

    #[test]
    fn the_keyframe_gap_of_a_file_follows_its_gop() {
        let short = clip("gop-short.mp4", &["-f", "lavfi", "-i", "testsrc=s=64x48:r=30:d=6", "-c:v", "mpeg4", "-g", "15"]);
        let long = clip("gop-long.mp4", &["-f", "lavfi", "-i", "testsrc=s=64x48:r=30:d=6", "-c:v", "mpeg4", "-g", "250"]);
        let within = Time::from_ticks(4 * TICKS_PER_SECOND);
        let go = AtomicBool::new(false);
        let gap = probe_keyframe_gap(&short, within, &go).expect("probe").expect("a gap");
        assert!((gap.ticks() - TICKS_PER_SECOND / 2).abs() <= FRAME, "{gap:?}");
        let gap = probe_keyframe_gap(&long, within, &go).expect("probe").expect("a gap");
        assert!(gap >= within, "{gap:?}");
        let sound = clip("gop-sound.m4a", &["-f", "lavfi", "-i", "sine=f=440:d=1", "-c:a", "aac"]);
        assert!(probe_keyframe_gap(&sound, within, &go).is_err(), "no video stream");
        assert!(probe_keyframe_gap(&long, within, &AtomicBool::new(true)).is_err(), "a cancelled read stops with an error");
    }

    #[test]
    fn video_and_audio_each_report_their_own_length() {
        let path = clip("both.mp4", &["-f", "lavfi", "-i", "color=c=gray:s=64x64:r=30:d=1", "-f", "lavfi", "-i", "sine=f=440:d=2", "-c:v", "mpeg4", "-c:a", "aac"]);
        let probe = probe_media(&path).expect("probe");
        assert!(probe.has_video && probe.has_audio);
        assert_within_a_frame(probe.video_duration, 1);
        assert_within_a_frame(probe.audio_duration, 2);
    }

    #[test]
    fn a_video_only_file_has_no_audio() {
        let path = clip("video-only.mp4", &["-f", "lavfi", "-i", "color=c=gray:s=64x64:r=30:d=2", "-an", "-c:v", "mpeg4"]);
        let probe = probe_media(&path).expect("probe");
        assert!(probe.has_video && !probe.has_audio);
        assert_eq!(probe.audio_duration, None);
        assert_within_a_frame(probe.video_duration, 2);
    }

    #[test]
    fn an_audio_only_file_has_no_video() {
        let path = clip("audio-only.wav", &["-f", "lavfi", "-i", "sine=f=440:d=2", "-c:a", "pcm_s16le"]);
        let probe = probe_media(&path).expect("probe");
        assert!(probe.has_audio && !probe.has_video);
        assert_eq!(probe.video_duration, None);
        assert_within_a_frame(probe.audio_duration, 2);
    }

    #[test]
    fn a_stream_with_no_stated_length_uses_the_container() {
        let path = clip("video-only.mkv", &["-f", "lavfi", "-i", "color=c=gray:s=64x64:r=30:d=2", "-an", "-c:v", "mpeg4"]);
        let probe = probe_media(&path).expect("probe");
        assert_within_a_frame(probe.video_duration, 2);
    }

    #[test]
    fn cover_art_is_not_video() {
        let path = clip("cover.m4a", &["-f", "lavfi", "-i", "sine=f=440:d=1", "-f", "lavfi", "-i", "color=c=gray:s=64x64:d=1", "-frames:v", "1", "-c:a", "aac", "-c:v", "mjpeg", "-disposition:v", "attached_pic"]);
        let probe = probe_media(&path).expect("probe");
        assert!(probe.has_audio);
        assert!(!probe.has_video, "the attached picture must not count");
    }

    #[test]
    fn a_corrupt_file_is_refused_and_says_why() {
        let path = scratch_file("corrupt.mp4", &[0xA5; 8192]);
        let error = probe_media(&path).expect_err("garbage");
        assert!(error.contains("corrupt.mp4") && error.contains("avformat_open_input"), "{error}");
    }

    #[test]
    fn a_file_without_audio_or_video_streams_is_refused() {
        let path = scratch_file("subtitles.srt", b"1\r\n00:00:00,000 --> 00:00:01,000\r\nhello\r\n");
        let error = probe_media(&path).expect_err("no streams to edit");
        assert!(error.contains("no video or audio stream"), "{error}");
    }

    #[test]
    fn a_missing_file_is_refused() {
        let error = probe_media(Path::new("does-not-exist.mp4")).expect_err("missing");
        assert!(error.contains("does-not-exist.mp4"), "{error}");
    }
}
