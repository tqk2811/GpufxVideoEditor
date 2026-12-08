//! Compound clips through the real compositor on the real GPU: a compound clip with no effect and
//! no motion draws the same pixels as its tracks laid flat on the timeline. Skips, with a message,
//! when no Direct3D 12 hardware adapter is available.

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
        let dir = std::env::temp_dir().join(format!("gpufx-compound-{tag}-{}", std::process::id()));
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

fn run(gpu: &Arc<Gpu>, tracks: &str, compounds: &str) -> Vec<Vec<u8>> {
    let json = format!(r#"{{"version":1,"output":{{"width":{WIDTH},"height":{HEIGHT},"frame_rate":{{"num":90000,"den":{FRAME}}}}},"tracks":[{tracks}],"compounds":[{compounds}]}}"#);
    let project = Project::from_json(&json).expect("project parses");
    let paths = Arc::new(ProjectPaths::new(Path::new(&format!("{}/test.json", clips_dir().display())), vec![packages_root()]));
    let errors = validate(&project, paths.as_ref());
    assert!(errors.is_empty(), "invalid project: {errors:?}");
    let mut compositor = D3d12Compositor::new(gpu.clone(), paths, WIDTH, HEIGHT).expect("a compositor");
    let mut capture = Capture(Vec::new());
    render(&project, &mut compositor, &mut capture).expect("rendered");
    capture.0
}

/// The stripes over three frames from `start` on track 0, and the stripes at their own size over
/// the right half on track 1, from `start` + one frame.
fn two_tracks(stripes: &Stripes, start: i64) -> [String; 2] {
    let path = json_path(&stripes.path());
    let below = format!(r#"{{"clips":[{{"source":"{path}","start":{start},"source_in":0,"duration":{}}}]}}"#, 3 * FRAME);
    let above = format!(r#"{{"clips":[{{"source":"{path}","start":{},"source_in":0,"duration":{},"placement":{{"x":0.5,"y":0.0,"width":1.0}}}}]}}"#, start + FRAME, 2 * FRAME);
    [below, above]
}

fn assert_same(flat: &[Vec<u8>], nested: &[Vec<u8>]) {
    assert_eq!(flat.len(), nested.len(), "frame count");
    for (index, (a, b)) in flat.iter().zip(nested).enumerate() {
        let worst = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
        assert!(worst <= 2, "frame {index}: pixels differ by up to {worst}");
    }
}

#[test]
fn a_compound_of_two_tracks_draws_the_same_pixels_as_the_tracks_laid_flat() {
    let _lock = gpu_lock();
    let Some(gpu) = gpu() else { return };
    let stripes = Stripes::new("flat");
    let [below, above] = two_tracks(&stripes, 0);
    let flat = run(&gpu, &format!("{below},{above}"), "");
    assert_eq!(flat.len(), 3);
    let nested = run(&gpu, &format!(r#"{{"clips":[{{"source":"compound:1","start":0,"source_in":0,"duration":{}}}]}}"#, 3 * FRAME), &format!(r#"{{"id":"1","tracks":[{below},{above}]}}"#));
    assert_same(&flat, &nested);
}

#[test]
fn a_moved_and_trimmed_compound_clip_shows_its_compound_from_its_source_in() {
    let _lock = gpu_lock();
    let Some(gpu) = gpu() else { return };
    let stripes = Stripes::new("trim");
    // On the flat timeline the two tracks start one frame before the timeline does, so the
    // first frame of the timeline is their second frame.
    let [below, above] = two_tracks(&stripes, 0);
    let flat = run(&gpu, &format!("{below},{above}"), "");
    let nested = run(&gpu, &format!(r#"{{"clips":[{{"source":"compound:1","start":{FRAME},"source_in":{FRAME},"duration":{}}}]}}"#, 2 * FRAME), &format!(r#"{{"id":"1","tracks":[{below},{above}]}}"#));
    assert_eq!(nested.len(), 3);
    assert!(nested[0].iter().all(|&v| v == 0) || nested[0].chunks(4).all(|p| p[..3] == [0, 0, 0]), "nothing before the clip");
    assert_same(&flat[1..], &nested[1..]);
}
