//! Seeks into sources whose first frame after a seek may come later than the frame asked for:
//! open-GOP H.264 (leading B-frames before each keyframe in display order reference the GOP
//! before it) in MP4, MKV and MPEG-TS. Every frame asked for straight after opening, and after
//! jumps back, must be the one a decoder going forward from the start shows at that time.

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use common::*;
use d3d12_backend::{Gpu, SequentialDecoder};
use engine::render::Decoder;
use engine::Time;

fn gpu() -> Option<Arc<Gpu>> {
    match Gpu::create_hardware() {
        Ok(Some(gpu)) => Some(Arc::new(gpu)),
        Ok(None) => {
            assert!(!required(), "no D3D12 hardware adapter is available and GPUFX_REQUIRE_X264 is set");
            eprintln!("skipping: no D3D12 hardware adapter is available");
            None
        }
        Err(message) => panic!("opening the GPU failed: {message}"),
    }
}

/// Whether `GPUFX_REQUIRE_X264=1` asks for a failure instead of a skip when libx264 or the GPU is
/// missing.
fn required() -> bool {
    std::env::var("GPUFX_REQUIRE_X264").is_ok_and(|value| value == "1")
}

/// Frames of the open-GOP clips: 4 s at 30 fps, a keyframe every 30 frames.
const FRAMES: i64 = 120;
const GOP: i64 = 30;

/// An open-GOP H.264 clip with three B-frames in `extension`'s container, made by the libx264 of
/// the ffmpeg on PATH; `None` (the test skips) when that ffmpeg has no libx264.
fn open_gop_clip(extension: &str) -> Option<PathBuf> {
    let has_x264 = Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output().is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("libx264"));
    if !has_x264 {
        assert!(!required(), "the ffmpeg on PATH has no libx264 and GPUFX_REQUIRE_X264 is set");
        eprintln!("skipping: the ffmpeg on PATH has no libx264 for an open-GOP clip");
        return None;
    }
    let dir = clips_dir();
    std::fs::create_dir_all(&dir).expect("create the clips directory");
    let params = format!("open_gop=1:keyint={GOP}:min-keyint={GOP}:scenecut=0:bframes=3:b-adapt=0:b-pyramid=none");
    // The parameters are in the name, so a change to them makes a new clip instead of reusing one.
    let stem = format!("open-gop-{FRAMES}f-{}", params.replace([':', '='], "-"));
    let path = dir.join(format!("{stem}.{extension}"));
    if !path.is_file() {
        let temporary = dir.join(format!("{stem}.{}.tmp.{extension}", std::process::id()));
        let source = format!("testsrc2=s=320x180:r=30:d={}", FRAMES / 30);
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-y", "-v", "error", "-f", "lavfi", "-i", &source, "-c:v", "libx264", "-pix_fmt", "yuv420p", "-x264-params", &params])
            .arg(&temporary)
            .status()
            .expect("ffmpeg runs");
        assert!(status.success(), "generating {} failed", path.display());
        if std::fs::rename(&temporary, &path).is_err() {
            let _ = std::fs::remove_file(&temporary);
            assert!(path.is_file(), "publishing {} failed", path.display());
        }
    }
    Some(path)
}

fn at(frame: i64) -> Time {
    Time::from_ticks(frame * FRAME)
}

/// The timestamps a decoder going forward from the first frame shows at each frame time.
fn forward_pts(gpu: &Gpu, clip: &std::path::Path) -> Vec<i64> {
    let mut forward = SequentialDecoder::open(clip, gpu.raw_device()).expect("open the clip");
    (0..FRAMES).map(|n| forward.frame_at(at(n)).expect("a frame").pts).collect()
}

/// The frames around each keyframe after the first: the leading B-frames just before it, the
/// keyframe and the frames just after it.
fn targets() -> Vec<i64> {
    (1..FRAMES / GOP).flat_map(|k| k * GOP - 4..k * GOP + 3).collect()
}

fn seeks_land_on_the_frame_asked_for(extension: &str) {
    let _lock = gpu_lock();
    let Some(clip) = open_gop_clip(extension) else { return };
    let Some(gpu) = gpu() else { return };
    let expected = forward_pts(&gpu, &clip);
    let mut wrong = Vec::new();
    for n in targets() {
        // A fresh decoder: its first request seeks.
        let mut decoder = SequentialDecoder::open(&clip, gpu.raw_device()).expect("open the clip");
        let got = decoder.frame_at(at(n)).expect("a frame").pts;
        if got != expected[n as usize] {
            wrong.push(format!("frame {n} after opening: pts {got}, expected {}", expected[n as usize]));
        }
    }
    // One decoder jumping back each time, so every request seeks.
    let mut decoder = SequentialDecoder::open(&clip, gpu.raw_device()).expect("open the clip");
    decoder.frame_at(at(FRAMES - 1)).expect("the last frame");
    for n in targets().into_iter().rev() {
        let got = decoder.frame_at(at(n)).expect("a frame").pts;
        if got != expected[n as usize] {
            wrong.push(format!("frame {n} after a jump back: pts {got}, expected {}", expected[n as usize]));
        }
    }
    assert!(wrong.is_empty(), "{extension}: {} wrong frames:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn seeks_into_an_open_gop_mp4_land_on_the_frame_asked_for() {
    seeks_land_on_the_frame_asked_for("mp4");
}

#[test]
fn seeks_into_an_open_gop_mkv_land_on_the_frame_asked_for() {
    seeks_land_on_the_frame_asked_for("mkv");
}

#[test]
fn seeks_into_an_open_gop_mpeg_ts_land_on_the_frame_asked_for() {
    seeks_land_on_the_frame_asked_for("ts");
}
