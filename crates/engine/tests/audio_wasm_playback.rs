//! A WASM audio plugin that fails during playback: what was mixed ahead with it must go at once,
//! so the old audio is never heard again (user chốt 2026-12-12). Its own test binary, because it
//! replaces the process-wide table of audio filters.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use engine::audio_filter::{FilterChain, FilterStage};
use engine::render::{ClipKey, RenderError};
use engine::{audio_channel, load_wasm_module, AudioSource, take_audio_plugin_errors, WasmPlugin, WasmSlot};

/// Timeline samples per second.
const RATE: i64 = 48_000;

/// A pass-through plugin that traps once it reaches clip frame `2 * RATE`.
fn failing_late() -> FilterChain {
    let wat = format!(
        r#"(module
  (memory (export "memory") 4)
  (global $heap (mut i32) (i32.const 4096))
  (func (export "gpufx_abi_version") (result i32) i32.const 1)
  (func (export "gpufx_param_count") (result i32) i32.const 0)
  (func (export "gpufx_param_info") (param $i i32) (param $out i32) (result i32) i32.const 1)
  (func (export "gpufx_alloc") (param $n i32) (result i32) (local $p i32)
    global.get $heap
    local.set $p
    (global.set $heap (i32.and (i32.add (i32.add (global.get $heap) (local.get $n)) (i32.const 15)) (i32.const -16)))
    local.get $p)
  (func (export "gpufx_init") (param $rate i32) (param $channels i32) (param $max i32) (param $params i32) (result i32) i32.const 0)
  (func (export "gpufx_reset"))
  (func (export "gpufx_tail_seconds") (result f32) f32.const 0)
  (func (export "gpufx_process") (param $in i32) (param $out i32) (param $n i32) (param $clip i64) (result i32)
    (if (i64.ge_s (i64.add (local.get $clip) (i64.extend_i32_u (local.get $n))) (i64.const {limit})) (then unreachable))
    (memory.copy (local.get $out) (local.get $in) (i32.shl (local.get $n) (i32.const 3)))
    i32.const 0)
)"#,
        limit = 2 * RATE
    );
    let module = load_wasm_module(&wat::parse_str(wat).expect("valid WAT")).expect("the module loads");
    let values = module.resolve(&BTreeMap::new()).expect("no parameters");
    let name = "late-failure/wasm/late.wasm".to_owned();
    let plugin = WasmSlot(Some(Arc::new(WasmPlugin { name: name.clone(), module, values })));
    FilterChain { pitch: 0.0, stages: vec![FilterStage::Wasm { module: name, params: BTreeMap::new(), controls: Vec::new(), plugin }] }
}

/// A steady tone that is never silent, so any non-zero sample is the clip's audio.
struct Tone;

impl AudioSource for Tone {
    fn read(&mut self, _key: ClipKey, _source: &str, _position: i64, out: &mut [f32]) -> Result<(), RenderError> {
        out.fill(0.25);
        Ok(())
    }
}

#[test]
fn a_plugin_that_fails_drops_the_audio_already_mixed_with_it() {
    engine::set_audio_filters(engine::AudioFilters::new([("late-failure/item".to_owned(), failing_late())]));
    let mut clip = common::clip("tone.wav", 0, 0, 4 * 90_000);
    clip.audio_filter = Some("late-failure/item".to_owned());
    let mut project = common::project(3000, vec![common::track(vec![clip], Vec::new())]);
    project.output.audio = Some(engine::AudioOutput { sample_rate: RATE as u32, channels: 2, bitrate: 128_000 });
    let block = 4800usize;
    let (mut producer, mut consumer, _clock) = audio_channel(project, block, 64);

    // The first second is mixed ahead while the plugin still works: it is the clip's audio.
    producer.prepare(&mut Tone, RATE as usize).expect("mixed");
    let _ = take_audio_plugin_errors();
    // Mixing on reaches the frame where the plugin traps.
    producer.prepare(&mut Tone, 2 * RATE as usize).expect("mixed");
    assert_eq!(take_audio_plugin_errors().len(), 1, "the failure is reported");

    // Nothing the device gets from here is the old audio, not even what was ready before.
    producer.prepare(&mut Tone, 3 * RATE as usize).expect("mixed");
    let mut heard = vec![1.0f32; block * 2];
    let mut frames = 0;
    while frames < 3 * RATE as usize {
        let report = consumer.pull(&mut heard);
        if report.played == 0 {
            break;
        }
        assert!(heard[..report.played * 2].iter().all(|sample| *sample == 0.0), "old audio played at frame {frames}");
        frames += report.played;
    }
    assert!(frames >= RATE as usize, "the timeline played on, silent ({frames} frames)");
}
