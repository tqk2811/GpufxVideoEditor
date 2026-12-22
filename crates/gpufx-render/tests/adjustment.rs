//! Adjustment clips through the real compositor on the real GPU: the clip's effects change the
//! picture of the tracks below it, mixed by its opacity, only while it lasts, and the tracks above
//! are drawn over the result. Skips, with a message, when no Direct3D 12 hardware adapter is
//! available.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::*;
use d3d12_backend::{D3d12Compositor, Gpu, ProjectPaths};
use engine::render::{render, FrameSink, RenderError};
use engine::{validate, Project};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 36;

fn gpu() -> Option<Arc<Gpu>> {
    match Gpu::create_hardware() {
        Ok(Some(gpu)) => Some(Arc::new(gpu)),
        Ok(None) => {
            assert!(std::env::var_os("GPUFX_REQUIRE_GPU").is_none(), "GPUFX_REQUIRE_GPU is set, but there is no hardware adapter");
            eprintln!("skipping: no D3D12 hardware adapter is available");
            None
        }
        Err(message) => panic!("opening the GPU failed: {message}"),
    }
}

/// Vertical stripes one pixel wide, white and black, as a PNG in a folder removed on drop.
struct Stripes(PathBuf);

impl Stripes {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gpufx-adjustment-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("folder");
        let path = dir.join("stripes.png");
        let mut encoder = png::Encoder::new(std::fs::File::create(&path).expect("create"), WIDTH, HEIGHT);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let data: Vec<u8> = (0..WIDTH * HEIGHT).flat_map(|i| stripe(i % WIDTH)).collect();
        encoder.write_header().expect("header").write_image_data(&data).expect("data");
        Self(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.join("stripes.png")
    }
}

impl Drop for Stripes {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stripe(x: u32) -> [u8; 4] {
    if x % 2 == 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }
}

/// Every frame, in order.
struct Capture(Vec<Vec<u8>>);

impl FrameSink for Capture {
    fn write_frame(&mut self, _index: i64, rgba: &[u8]) -> Result<(), RenderError> {
        self.0.push(rgba.to_vec());
        Ok(())
    }
}

fn run(gpu: &Arc<Gpu>, tracks: &str) -> Vec<Vec<u8>> {
    let json = format!(r#"{{"version":1,"output":{{"width":{WIDTH},"height":{HEIGHT},"frame_rate":{{"num":90000,"den":{FRAME}}}}},"tracks":[{tracks}]}}"#);
    let project = Project::from_flat_json(&json).expect("project parses").layered();
    let paths = Arc::new(ProjectPaths::new(Path::new(&format!("{}/test.json", clips_dir().display())), vec![packages_root()]));
    let errors = validate(&project, paths.as_ref());
    assert!(errors.is_empty(), "invalid project: {errors:?}");
    let mut compositor = D3d12Compositor::new(gpu.clone(), paths, WIDTH, HEIGHT).expect("a compositor");
    let mut capture = Capture(Vec::new());
    render(&project, &mut compositor, &mut capture).expect("rendered");
    capture.0
}

fn red(rgba: &[u8], x: u32, y: u32) -> u8 {
    rgba[((y * WIDTH + x) * 4) as usize]
}

/// The stripes on track 0 for three frames, an adjustment clip pixelating in blocks of 4 over the
/// middle frame on track 1 (with `motion`), and the stripes again on track 2, at their own size over the right half.
fn layered(stripes: &Stripes, motion: &str) -> String {
    let path = json_path(&stripes.path());
    let below = format!(r#"{{"clips":[{{"source":"{path}","start":0,"source_in":0,"duration":{}}}]}}"#, 3 * FRAME);
    let adjustment = format!(r#"{{"clips":[{{"source":"adjustment:","start":{FRAME},"source_in":0,"duration":{FRAME}{motion},"effects":[{{"package":"packages/gpufx/ffmpeg/pixelate","params":{{"block":4}}}}]}}]}}"#);
    let above = format!(r#"{{"clips":[{{"source":"{path}","start":0,"source_in":0,"duration":{},"placement":{{"x":0.5,"y":0.0,"width":1.0}}}}]}}"#, 3 * FRAME);
    format!("{below},{adjustment},{above}")
}

fn assert_stripes(rgba: &[u8], what: &str) {
    for (x, y) in [(40, 25), (41, 25), (60, 30), (61, 30), (2, 2), (3, 2)] {
        assert_eq!(red(rgba, x, y), stripe(x)[0], "{what}: the stripes at ({x}, {y})");
    }
}

#[test]
fn an_adjustment_clip_changes_only_the_tracks_below_and_only_while_it_lasts() {
    let _lock = gpu_lock();
    let Some(gpu) = gpu() else { return };
    let stripes = Stripes::new("range");
    let frames = run(&gpu, &layered(&stripes, ""));
    assert_eq!(frames.len(), 3);
    assert_stripes(&frames[0], "before the clip");
    assert_stripes(&frames[2], "after the clip");
    let middle = &frames[1];
    for y in 4..32 {
        for x in 4..28 {
            let value = red(middle, x, y);
            assert!((96..=160).contains(&value), "below, the mean of the stripes at ({x}, {y}): {value}");
        }
    }
    // The track above is drawn over the adjusted picture, untouched.
    for (x, y) in [(40, 25), (41, 25), (60, 10), (61, 10)] {
        assert_eq!(red(middle, x, y), stripe(x)[0], "above, the stripes at ({x}, {y})");
    }
}

#[test]
fn an_adjustment_clip_mixes_its_result_with_the_picture_below_by_its_opacity() {
    let _lock = gpu_lock();
    let Some(gpu) = gpu() else { return };
    let stripes = Stripes::new("opacity");
    let frames = run(&gpu, &layered(&stripes, r#","motion":{"opacity":0.5}"#));
    let middle = &frames[1];
    // Half the stripes and half their mean: white goes to about 191 and black to about 64.
    for y in 4..32 {
        for x in 4..28 {
            let value = i32::from(red(middle, x, y));
            let wanted = if x % 2 == 0 { 191 } else { 64 };
            assert!((value - wanted).abs() <= 24, "at ({x}, {y}): {value}, wanted about {wanted}");
        }
    }
}

#[test]
fn an_adjustment_with_a_smaller_frame_changes_only_inside_its_frame() {
    let _lock = gpu_lock();
    let Some(gpu) = gpu() else { return };
    let stripes = Stripes::new("frame");
    // The adjustment's layer is the top-left quarter of the frame (spec, "Render" step 3).
    let frames = run(&gpu, &layered(&stripes, r#","placement":{"x":0.0,"y":0.0,"width":0.5}"#));
    let middle = &frames[1];
    for y in 4..14 {
        for x in 4..28 {
            let value = red(middle, x, y);
            assert!((96..=160).contains(&value), "inside the frame, the mean of the stripes at ({x}, {y}): {value}");
        }
    }
    for y in 22..34 {
        for x in 2..30 {
            assert_eq!(red(middle, x, y), stripe(x)[0], "below the frame, the stripes at ({x}, {y})");
        }
    }
}
