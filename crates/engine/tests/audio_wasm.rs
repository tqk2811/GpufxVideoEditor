//! The `wasm` stage of the audio filters, with modules written by hand in WAT: the ABI, determinism
//! over chunks, seeks and reused instances, and the safety of a plugin that fails.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use engine::audio_filter::{FilterCache, FilterChain, FilterStage, VoiceProcessor};
use engine::render::RenderError;
use engine::{check_controls, load_wasm_module, take_audio_plugin_errors, WasmControl, WasmPlugin, WasmSlot};

/// The description of a parameter as `gpufx_param_info` writes it, as a WAT data string.
fn info(id: &str, min: f32, max: f32, default: f32) -> String {
    let mut bytes = id.as_bytes().to_vec();
    bytes.resize(32, 0);
    for value in [min, max, default] {
        bytes.extend(value.to_le_bytes());
    }
    bytes.iter().map(|b| format!("\\{b:02x}")).collect()
}

/// The pieces of a module that change from test to test.
struct Parts<'a> {
    imports: &'a str,
    abi: i32,
    /// `(id, min, max, default)` of each parameter.
    params: &'a [(&'a str, f32, f32, f32)],
    /// The body of `gpufx_init`; `$params` holds the parameters.
    init: &'a str,
    reset: &'a str,
    /// The body run for each frame `$k` (from 0): `$l` and `$r` hold the input and become the
    /// output; `$clip` is the clip frame of the first frame.
    frame: &'a str,
    /// What `gpufx_process` returns.
    status: i32,
    extra: &'a str,
    memory_pages: u32,
}

impl Default for Parts<'_> {
    fn default() -> Self {
        Parts { imports: "", abi: 1, params: &[], init: "", reset: "", frame: "", status: 0, extra: "", memory_pages: 4 }
    }
}

fn wat(parts: &Parts) -> String {
    let data: String = parts.params.iter().map(|(id, min, max, default)| info(id, *min, *max, *default)).collect();
    format!(
        r#"(module
  {imports}
  (memory (export "memory") {pages})
  (global $heap (mut i32) (i32.const 4096))
  (global $g0 (mut f32) (f32.const 0))
  (global $s0 (mut f32) (f32.const 0))
  (global $s1 (mut f32) (f32.const 0))
  (data (i32.const 0) "{data}")
  (func (export "gpufx_abi_version") (result i32) i32.const {abi})
  (func (export "gpufx_param_count") (result i32) i32.const {count})
  (func (export "gpufx_param_info") (param $i i32) (param $out i32) (result i32)
    (memory.copy (local.get $out) (i32.mul (local.get $i) (i32.const 44)) (i32.const 44))
    i32.const 0)
  (func (export "gpufx_alloc") (param $n i32) (result i32) (local $p i32)
    global.get $heap
    local.set $p
    (global.set $heap (i32.and (i32.add (i32.add (global.get $heap) (local.get $n)) (i32.const 15)) (i32.const -16)))
    local.get $p)
  (func (export "gpufx_init") (param $rate i32) (param $channels i32) (param $max i32) (param $params i32) (result i32)
    {init}
    i32.const 0)
  (func (export "gpufx_reset")
    {reset})
  (func (export "gpufx_process") (param $in i32) (param $out i32) (param $n i32) (param $clip i64) (result i32)
    (local $k i32) (local $l f32) (local $r f32)
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $k) (local.get $n)))
        (local.set $l (f32.load (i32.add (local.get $in) (i32.shl (local.get $k) (i32.const 3)))))
        (local.set $r (f32.load offset=4 (i32.add (local.get $in) (i32.shl (local.get $k) (i32.const 3)))))
        {frame}
        (f32.store (i32.add (local.get $out) (i32.shl (local.get $k) (i32.const 3))) (local.get $l))
        (f32.store offset=4 (i32.add (local.get $out) (i32.shl (local.get $k) (i32.const 3))) (local.get $r))
        (local.set $k (i32.add (local.get $k) (i32.const 1)))
        (br $next)))
    i32.const {status})
  {extra}
)"#,
        imports = parts.imports,
        pages = parts.memory_pages,
        abi = parts.abi,
        count = parts.params.len(),
        init = parts.init,
        reset = parts.reset,
        frame = parts.frame,
        status = parts.status,
        extra = parts.extra,
    )
}

fn module_bytes(parts: &Parts) -> Vec<u8> {
    wat::parse_str(wat(parts)).expect("the test module is valid WAT")
}

const GAIN: Parts<'static> = Parts {
    imports: "",
    abi: 1,
    params: &[("gain", 0.0, 4.0, 1.0)],
    init: "(global.set $g0 (f32.load (local.get $params)))",
    reset: "",
    frame: "(local.set $l (f32.mul (local.get $l) (global.get $g0))) (local.set $r (f32.mul (local.get $r) (global.get $g0)))",
    status: 0,
    extra: "",
    memory_pages: 4,
};

/// The left channel becomes the clip frame divided by a million; the right is left alone.
const ENVELOPE: Parts<'static> = Parts {
    imports: "",
    abi: 1,
    params: &[],
    init: "",
    reset: "",
    frame: "(local.set $l (f32.div (f32.convert_i64_s (i64.add (local.get $clip) (i64.extend_i32_u (local.get $k)))) (f32.const 1000000)))",
    status: 0,
    extra: "",
    memory_pages: 4,
};

/// An echo of itself that decays (out = in + 0.5 * out before), with a short tail.
const STATEFUL: Parts<'static> = Parts {
    imports: "",
    abi: 1,
    params: &[],
    init: "",
    reset: "(global.set $s0 (f32.const 0)) (global.set $s1 (f32.const 0))",
    frame: "(local.set $l (f32.add (local.get $l) (f32.mul (global.get $s0) (f32.const 0.5)))) (global.set $s0 (local.get $l))
            (local.set $r (f32.add (local.get $r) (f32.mul (global.get $s1) (f32.const 0.5)))) (global.set $s1 (local.get $r))",
    status: 0,
    extra: r#"(func (export "gpufx_tail_seconds") (result f32) f32.const 0.01)"#,
    memory_pages: 4,
};

fn chain_of(parts: &Parts, name: &str, params: &[(&str, f64)]) -> FilterChain {
    let module = load_wasm_module(&module_bytes(parts)).expect("the module loads");
    let params: BTreeMap<String, f64> = params.iter().map(|(id, value)| (id.to_string(), *value)).collect();
    let values = module.resolve(&params).expect("the values are in range");
    let plugin = WasmSlot(Some(Arc::new(WasmPlugin { name: name.to_owned(), module, values })));
    FilterChain { pitch: 0.0, stages: vec![FilterStage::Wasm { module: name.to_owned(), params, controls: Vec::new(), plugin }] }
}

/// Held by the tests that make plugins fail: the reports (`take_audio_plugin_errors`) are one list
/// for the whole process, so two such tests at once would take each other's.
fn reports_lock() -> std::sync::MutexGuard<'static, ()> {
    static REPORTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    REPORTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn source(span: (i64, i64)) -> impl Fn(i64, &mut [f32]) -> Result<(), RenderError> + Copy {
    move |at: i64, frames: &mut [f32]| {
        for (i, frame) in frames.chunks_exact_mut(2).enumerate() {
            let t = at + i as i64;
            let v = if (span.0..span.1).contains(&t) { ((t as f64 * 330.0 / 48_000.0) * std::f64::consts::TAU).sin() as f32 * 0.4 } else { 0.0 };
            frame[0] = v;
            frame[1] = -v;
        }
        Ok(())
    }
}

#[test]
fn a_gain_plugin_takes_its_parameter_from_the_preset() {
    let chain = chain_of(&GAIN, "gain.wasm", &[("gain", 2.0)]);
    let mut frames = vec![0.25f32, -0.5, 0.1, 0.0];
    VoiceProcessor::new(&chain).run_block(0, &mut frames);
    assert_eq!(frames, vec![0.5, -1.0, 0.2, 0.0]);
    // Its default when the preset leaves it out.
    let mut frames = vec![0.25f32, -0.5];
    VoiceProcessor::new(&chain_of(&GAIN, "gain.wasm", &[])).run_block(0, &mut frames);
    assert_eq!(frames, vec![0.25, -0.5]);
    // A block longer than one call is cut into calls.
    let mut long = vec![0.5f32; 2 * 10_000];
    VoiceProcessor::new(&chain).run_block(0, &mut long);
    assert!(long.iter().all(|v| *v == 1.0));
}

#[test]
fn the_parameters_of_a_preset_are_checked_against_the_module() {
    let module = load_wasm_module(&module_bytes(&GAIN)).unwrap();
    assert_eq!(module.params.len(), 1);
    assert_eq!((module.params[0].id.as_str(), module.params[0].min, module.params[0].max, module.params[0].default), ("gain", 0.0, 4.0, 1.0));
    assert_eq!(module.tail_seconds, 3.0, "the default tail");
    let set = |id: &str, value: f64| module.resolve(&BTreeMap::from([(id.to_owned(), value)]));
    assert!(set("gain", 4.0).is_ok());
    assert!(set("gain", 4.5).is_err(), "out of range");
    assert!(set("gain", f64::NAN).is_err());
    assert!(set("volume", 1.0).is_err(), "not declared");
    // The same bytes are compiled once.
    assert!(Arc::ptr_eq(&module, &load_wasm_module(&module_bytes(&GAIN)).unwrap()));
}

#[test]
fn an_envelope_follows_the_clip_frame_from_the_start_of_the_clip() {
    let span = (1000, 120_000);
    let chain = Arc::new(chain_of(&ENVELOPE, "envelope.wasm", &[]));
    let mut out = vec![0.0f32; 2 * 120_000];
    FilterCache::new(chain.clone(), span).read(0, &mut out, &mut source(span)).unwrap();
    for t in [1000usize, 1500, 48_000, 48_100, 96_000, 119_999] {
        let wanted = (t - 1000) as f32 / 1e6;
        assert!((out[2 * t] - wanted).abs() < 1e-6, "at {t}: {} for {wanted}", out[2 * t]);
    }
    // The second half of a split clip counts from its own start.
    let later = (60_000, 120_000);
    let mut half = vec![0.0f32; 2 * 10];
    FilterCache::new(chain, later).read(60_000, &mut half, &mut source(later)).unwrap();
    assert_eq!(half[0], 0.0);
    assert!((half[2 * 9] - 9.0 / 1e6).abs() < 1e-9);
}

#[test]
fn a_plugin_with_memory_gives_the_same_samples_wherever_reading_starts() {
    let span = (1000, 150_000);
    let chain = Arc::new(chain_of(&STATEFUL, "echo.wasm", &[]));
    assert_eq!(chain.preroll(), 480, "the tail the module gives");
    assert!(!chain.is_stateless());
    let mut whole = vec![0.0f32; 2 * 150_000];
    FilterCache::new(chain.clone(), span).read(0, &mut whole, &mut source(span)).unwrap();
    // A seek starts afresh a preroll before, though it reuses instances of this thread (each
    // reset first) in another order: the same samples but for what rings on past the preroll.
    for start in [47_000i64, 96_100, 1000, 47_000] {
        let mut block = vec![0.0f32; 2 * 3000];
        FilterCache::new(chain.clone(), span).read(start, &mut block, &mut source(span)).unwrap();
        let part = &whole[2 * start as usize..2 * (start as usize + 3000)];
        let worst = block.iter().zip(part).fold(0.0f32, |worst, (a, b)| worst.max((a - b).abs()));
        assert!(worst < 1e-3, "seek to {start} differs by {worst}");
    }
    // And the read in order is one long run.
    let mut reference = vec![0.0f32; 2 * 150_000];
    source(span)(0, &mut reference).unwrap();
    VoiceProcessor::for_clip(&chain, span.0).run_block(0, &mut reference);
    let worst = whole.iter().zip(&reference).fold(0.0f32, |worst, (a, b)| worst.max((a - b).abs()));
    assert!(worst < 1e-6, "the read differs from one run by {worst}");
    // The plugin really keeps something: without its echo the output is the input.
    let mut input = vec![0.0f32; 2 * 150_000];
    source(span)(0, &mut input).unwrap();
    assert!(whole.iter().zip(&input).any(|(a, b)| (a - b).abs() > 0.1));
}

#[test]
fn a_plugin_that_fails_gives_silence_and_is_reported_once() {
    let _reports = reports_lock();
    let input: Vec<f32> = (0..2 * 2000).map(|i| (i % 7) as f32 * 0.1).collect();
    for (name, parts) in [
        ("trap", Parts { frame: "unreachable", ..GAIN }),
        ("loop", Parts { frame: "(loop $forever (br $forever))", ..GAIN }),
        ("status", Parts { status: 3, ..GAIN }),
        ("abort", Parts { imports: r#"(import "env" "abort" (func $abort (param i32 i32 i32 i32)))"#, frame: "(call $abort (i32.const 0) (i32.const 0) (i32.const 0) (i32.const 0))", ..GAIN }),
        ("nan", Parts { frame: "(local.set $l (f32.div (f32.const 0) (f32.const 0)))", ..GAIN }),
    ] {
        let chain = chain_of(&Parts { params: &[("gain", 0.0, 4.0, 2.0)], ..parts }, &format!("{name}.wasm"), &[]);
        let _ = take_audio_plugin_errors();
        for _ in 0..3 {
            let mut frames = input.clone();
            VoiceProcessor::new(&chain).run_block(0, &mut frames);
            assert!(frames.iter().all(|sample| *sample == 0.0), "{name}: silence, not the dry input");
        }
        let errors = take_audio_plugin_errors();
        assert_eq!(errors.len(), 1, "{name}: {errors:?}");
        assert!(errors[0].contains(&format!("{name}.wasm")), "{errors:?}");
        let (plugin, why) = chain.plugin_failure().expect("marked failed");
        assert_eq!(plugin, format!("{name}.wasm"));
        assert!(!why.is_empty());
    }
}

#[test]
fn a_clip_with_a_failing_plugin_or_bad_values_is_a_problem_naming_it() {
    let _reports = reports_lock();
    // gpufx_init fails only for a gain above 3, so the preset (2) starts and a clip's 3.5 does not.
    let picky = Parts { params: &[("gain", 0.0, 4.0, 1.0)], init: "(global.set $g0 (f32.load (local.get $params))) (if (f32.gt (global.get $g0) (f32.const 3)) (then (unreachable)))", ..GAIN };
    let chain = chain_of(&picky, "picky.wasm", &[("gain", 2.0)]);
    let table = engine::AudioFilters::new([("pack/item".to_owned(), chain)]);
    let mut clip = common::clip("a", 0, 0, 90_000);
    clip.audio_filter = Some("pack/item".to_owned());
    let project = |clip: &engine::Clip| common::project(3000, vec![common::audio_track(vec![clip.clone()])]);
    assert!(engine::audio_filter_problems(&project(&clip), &table, true).is_empty());
    // Values the plugin does not take are refused, not clamped or dropped.
    for (id, value, words) in [("gain", 9.0, "from 0 to 4"), ("other", 1.0, "no plugin parameter \"other\""), ("gain", f64::NAN, "must be from")] {
        clip.audio_filter_params = [(id.to_owned(), value)].into();
        let problems = engine::audio_filter_problems(&project(&clip), &table, true);
        assert_eq!(problems.len(), 1, "{id}={value}");
        assert!(problems[0].to_string().contains(words), "{}", problems[0]);
        assert!(problems[0].to_string().contains("track 0, clip 0, audio filter pack/item"), "{}", problems[0]);
    }
    // A value in range whose init fails shows when probed, and names the plugin.
    clip.audio_filter_params = [("gain".to_owned(), 3.5)].into();
    assert!(clip.audio_filter_problem_in(&table).is_none(), "not started yet");
    let problems = engine::audio_filter_problems(&project(&clip), &table, true);
    assert_eq!(problems.len(), 1);
    assert!(problems[0].reason.contains("picky.wasm failed"), "{}", problems[0]);
    let _ = take_audio_plugin_errors();
    // A filter of a pack that is not there, and values without a filter.
    clip.audio_filter = Some("gone/item".to_owned());
    clip.audio_filter_params.clear();
    assert!(clip.audio_filter_problem_in(&table).unwrap().contains("not installed"));
    clip.audio_filter = None;
    clip.audio_filter_params = [("gain".to_owned(), 1.0)].into();
    assert!(clip.audio_filter_problem_in(&table).is_some());
}

#[test]
fn a_module_that_breaks_the_abi_is_refused() {
    let gain = |parts: Parts<'static>| module_bytes(&parts);
    for (name, bytes) in [
        ("an unknown import", gain(Parts { imports: r#"(import "env" "sin" (func (param f64) (result f64)))"#, ..GAIN })),
        ("a WASI import", gain(Parts { imports: r#"(import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))"#, ..GAIN })),
        ("abort of another type", gain(Parts { imports: r#"(import "env" "abort" (func (param i32)))"#, ..GAIN })),
        ("ABI version 2", gain(Parts { abi: 2, ..GAIN })),
        ("a memory over the limit", gain(Parts { memory_pages: 2000, ..GAIN })),
        ("an init that never ends", gain(Parts { init: "(loop $forever (br $forever))", ..GAIN })),
        ("a default out of its range", gain(Parts { params: &[("gain", 0.0, 4.0, 5.0)], ..GAIN })),
        ("an id that is not lower case", gain(Parts { params: &[("Gain", 0.0, 4.0, 1.0)], ..GAIN })),
        ("a parameter twice", gain(Parts { params: &[("gain", 0.0, 4.0, 1.0), ("gain", 0.0, 4.0, 1.0)], ..GAIN })),
        ("a tail of the wrong type", gain(Parts { extra: r#"(func (export "gpufx_tail_seconds") (result i32) i32.const 1)"#, ..GAIN })),
        ("not a module", b"not wasm at all".to_vec()),
        ("WAT text", wat(&GAIN).into_bytes()),
    ] {
        assert!(load_wasm_module(&bytes).is_err(), "{name} was accepted");
    }
    // A missing export.
    let text = wat(&GAIN).replace(r#"(func (export "gpufx_reset")"#, "(func");
    let error = load_wasm_module(&wat::parse_str(text).unwrap()).unwrap_err();
    assert!(error.contains("gpufx_reset"), "{error}");
    // A wrong type of export.
    let text = wat(&GAIN).replace("(param $clip i64)", "(param $clip i32)").replace("(local.get $clip)", "(i64.extend_i32_s (local.get $clip))");
    assert!(load_wasm_module(&wat::parse_str(text).unwrap()).is_err());
    // Too large.
    assert!(load_wasm_module(&vec![0u8; engine::MAX_WASM_MODULE_BYTES + 1]).is_err());
}

#[test]
fn the_controls_must_match_the_module_and_a_clip_sets_its_own_values() {
    let module = load_wasm_module(&module_bytes(&GAIN)).unwrap();
    let control = |min: f64, max: f64, default: f64| WasmControl { id: "gain".to_owned(), label: "gain".to_owned(), min, max, default, step: Some(0.1), unit: None };
    assert!(check_controls(&module, &[control(0.0, 4.0, 1.0)]).is_ok());
    assert!(check_controls(&module, &[control(0.0, 5.0, 1.0)]).is_err());
    assert!(check_controls(&module, &[control(0.0, 4.0, 2.0)]).is_err());
    assert!(check_controls(&module, &[]).is_err());
    let extra = WasmControl { id: "mix".to_owned(), ..control(0.0, 1.0, 1.0) };
    assert!(check_controls(&module, &[control(0.0, 4.0, 1.0), extra]).is_err());
    // A clip's values go over the preset's, held to the range; unknown ids are left out.
    let chain = chain_of(&GAIN, "gain.wasm", &[("gain", 2.0)]);
    let run = |chain: &FilterChain| {
        let mut frames = vec![0.25f32, -0.25];
        VoiceProcessor::new(chain).run_block(0, &mut frames);
        frames
    };
    assert_eq!(run(&chain), vec![0.5, -0.5]);
    let set = |pairs: &[(&str, f64)]| chain.with_clip_params(&pairs.iter().map(|(id, value)| (id.to_string(), *value)).collect());
    assert_eq!(run(&set(&[("gain", 3.0)])), vec![0.75, -0.75]);
    assert_eq!(run(&set(&[("gain", 9.0)])), vec![1.0, -1.0], "held to 4 at run time, but refused by the check");
    let given = |pairs: &[(&str, f64)]| pairs.iter().map(|(id, value)| (id.to_string(), *value)).collect::<BTreeMap<String, f64>>();
    assert!(chain.check_clip_params(&given(&[("gain", 9.0)])).is_err());
    assert!(chain.check_clip_params(&given(&[("other", 1.0)])).is_err());
    assert!(chain.check_clip_params(&given(&[("gain", 4.0)])).is_ok());
    assert_eq!(set(&[("other", 1.0)]), chain);
    assert_ne!(set(&[("gain", 3.0)]), chain, "another value is another chain, so a new cache and a new init");
    // On a clip.
    let table = engine::AudioFilters::new([("p/i".to_owned(), chain.clone())]);
    let mut clip = common::clip("a", 0, 0, 90_000);
    clip.audio_filter = Some("p/i".to_owned());
    clip.audio_filter_params.insert("gain".to_owned(), 3.0);
    assert_eq!(run(&clip.audio_filter_chain_in(&table).unwrap()), vec![0.75, -0.75]);
    assert!(serde_json::to_string(&clip).unwrap().contains(r#""audio_filter_params":{"gain":3.0}"#));
    clip.audio_filter_params.clear();
    assert_eq!(run(&clip.audio_filter_chain_in(&table).unwrap()), vec![0.5, -0.5]);
    assert!(!serde_json::to_string(&clip).unwrap().contains("audio_filter_params"), "left out when empty");
}

#[test]
fn threads_loading_the_same_new_bytes_at_once_share_one_module() {
    // Bytes no other test loads, so every thread misses the cache and compiles them.
    let bytes = module_bytes(&Parts { params: &[("gain", 0.0, 4.0, 3.25)], ..GAIN });
    let threads = 8;
    let barrier = std::sync::Barrier::new(threads);
    let loaded: Vec<Arc<engine::WasmModule>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    load_wasm_module(&bytes).expect("the module loads")
                })
            })
            .collect();
        handles.into_iter().map(|handle| handle.join().expect("no panic")).collect()
    });
    for module in &loaded {
        assert!(Arc::ptr_eq(module, &loaded[0]), "two compilations of the same bytes");
    }
    assert!(Arc::ptr_eq(&loaded[0], &load_wasm_module(&bytes).unwrap()), "the cache keeps the shared one");
}

#[test]
fn wasm_stages_are_read_strictly() {
    let chain: FilterChain = serde_json::from_str(r#"{"stages":[{"kind":"wasm","module":"shell-shock.wasm","params":{"ring_hz":4500}},{"kind":"gain","db":-3}]}"#).unwrap();
    assert!(engine::check_filter_chain(&chain).is_ok());
    assert!(matches!(&chain.stages[0], FilterStage::Wasm { plugin, .. } if plugin.0.is_none()));
    // Without a plugin loaded the stage passes its input through.
    let mut frames = vec![0.5f32, 0.25];
    VoiceProcessor::new(&FilterChain { pitch: 0.0, stages: vec![chain.stages[0].clone()] }).run_block(0, &mut frames);
    assert_eq!(frames, vec![0.5, 0.25]);
    assert!(serde_json::from_str::<FilterChain>(r#"{"stages":[{"kind":"wasm","module":"a.wasm","plugin":1}]}"#).is_err());
    for bad in [r#"{"stages":[{"kind":"wasm","module":"../a.wasm"}]}"#, r#"{"stages":[{"kind":"wasm","module":"wasm/a.wasm"}]}"#, r#"{"stages":[{"kind":"wasm","module":"a.dll"}]}"#] {
        let chain: FilterChain = serde_json::from_str(bad).unwrap();
        assert!(engine::check_filter_chain(&chain).is_err(), "{bad}");
    }
}
