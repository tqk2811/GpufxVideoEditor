//! Editing engine: project model, validation and frame scheduling.
//!
//! This crate is pure Rust. It has no GPU, FFmpeg or decoder dependency, so
//! everything here can be tested without media files or a graphics device.
//!
//! * [`Time`] is the timeline unit: an `i64` count of 1/90000 s ticks.
//! * [`Project`] is the flat model the engine works on; [`layer`] is the project file (version 2,
//!   the layer model), which [`Project::from_json`] reads (rejecting other versions).
//! * [`validate`] checks a project and reports every problem with its location.
//! * [`schedule`] turns a project and a frame index into the layers to composite.
//! * [`render`] drives a project through decoder, compositor and sink traits a backend implements.
//! * [`audio_schedule`] turns a project and a sample range into the source segments to mix.
//! * [`audio_mix`] sums those segments, reading sources through a trait a backend implements.
//! * [`audio_clock`] is the device-independent audio clock and pull API.
//! * [`edit`] holds the pure timeline edit commands and the undo history.
//!
//! Floating point is never used on timeline paths. Audio uses it only for gains and sample values.

pub mod audio_clock;
pub mod audio_mix;
pub mod audio_schedule;
pub mod beats;
pub mod denoise;
pub mod edit;
pub mod faces;
pub mod frame_rate;
pub mod karaoke;
pub mod keyframe;
pub mod layer;
pub mod layer_edit;
pub mod layer_render;
pub mod layer_view;
pub mod ken_burns;
pub mod motion_path;
pub mod project;
pub mod reframe;
pub mod render;
pub mod schedule;
pub mod speed_ramp;
pub mod stabilize;
pub mod srt;
pub mod stretch;
pub mod clip_animation;
pub mod per_unit;
pub mod polygon;
pub mod time;
pub mod tracker;
pub mod tracking;
pub mod validate;
pub mod audio_filter;
pub mod audio_wasm;

pub use audio_clock::{
    audio_channel, sample_time, AudioClock, AudioConsumer, AudioProducer, PrepareReport, PullReport,
};
pub use audio_mix::{mix_audio, mix_audio_with, AudioSource, MixReport};
pub use stretch::StretchStates;
pub use audio_schedule::{
    audio_sample_count, audio_segments, audio_segments_in, audio_segments_with, sample_position, AudioSegment, GainEnvelope, FilterSpan, MIX_CHANNELS,
    MIX_SAMPLE_RATE,
};
pub use edit::{
    add_censor_clip, censor_clip, add_adjustment_clip, adjustment_clip, set_censor, set_follow, set_lock, set_stabilize, set_effect_region, set_motion_track, remove_motion_track, set_track_sample, set_track_smooth, bake_follow, bake_lock, MAX_BAKED_KEYFRAMES, apply_track_run, fit_track_run, TrackRun,
    add_clip, add_effect, add_subtitle_track, add_text_clip, restyle_track, text_clip, ClipRestyle, set_text, set_animation, add_track, remove_track, add_transition, add_transition_report, set_animation_report, ReleasedHold, clip_at, delete_clip, move_clip,
    nearest_free_start, remove_effect, remove_keyframe, remove_transition, set_effect_params, set_effect_params_at, set_fades, set_gain, set_denoise, set_matte, set_voice, set_audio_filter, set_audio_filter_params, add_marker, add_marker_report, remove_marker, move_marker, move_marker_report, set_marker, set_beats, set_source_beats, split_clip_at_times, beat_layout, arrange_on_beats,
    set_frame_rate, set_keyframe, set_ken_burns, set_motion_path, set_motion_value, set_muted, set_opacity, set_output_size, set_placement, set_reverse, set_rotation, set_speed, set_speed_ramp, freeze_frame, FREEZE_FRAME_LENGTH, set_track_hidden, set_track_locked, set_transition_params, split_clip, trim_end, trim_source_in, trim_start, EditError, EditHistory,
};
pub use karaoke::{clip_words, karaoke_problem, KaraokeLook, KaraokeMode, KaraokeWord, TextKaraoke, WordState, WordStyle, MAX_KARAOKE_SCALE};
pub use ken_burns::{clip_seed as ken_burns_clip_seed, plan as ken_burns_plan, KenBurnsPlan, KenBurnsPreset, DEFAULT_KEN_BURNS_STRENGTH, MAX_KEN_BURNS_STRENGTH};
pub use keyframe::{
    effects_at, keyframe_neighbors, keyframe_tolerance, nearest_keyframe, nearest_keyframe_inside, sample_keyframes, upsert_keyframe, ClipMotion, ClipProperty, ClipTransform, Easing, Keyframe, KeyframeTarget, MAX_KEYFRAMES, MAX_KEYFRAME_TIME, MAX_ROTATION,
};
pub use project::{
    ClipPlacement, ClipCrop, PlacedRect, CensorContent, CensorMode, EffectRegion, RegionShape, CENSOR_SOURCE, ADJUSTMENT_SOURCE, CENSOR_ASPECT_RANGE, MAX_CENSOR_BLOCK, MAX_CENSOR_BLUR, REGION_EFFECTS, MAX_PLACEMENT_OFFSET, MAX_PLACEMENT_WIDTH, MIN_PLACEMENT_WIDTH,
    Beat, ClipBeats, Marker, MAX_BEATS, MAX_MARKER_LABEL, MAX_TEMPO, ClipDenoise, ClipMatte, MatteModel, MAX_MATTE_PIXELS, MAX_MATTE_TEMPORAL, ClipVoice, DenoiseMode, VoicePreset, MAX_PITCH_SEMITONES, ROBOT_HZ,
    AudioOutput, Clip, ClipOrigin, TrackOrigin, TrackRef, ClipSlot, SlotKind, MAX_SLOT_INDEX, Effect, LoadError, Output, Project, SubtitleTrack, Track, TrackKind, Transition,
    FontRef, Rgba, TextAlign, ClipAnimation, AnimationRef, TextBackground, TextContent, TextOutline, TextShadow, TextInnerShadow, TextPaint, GradientStop, TextTexture, TextureFit, TextImageRef, TexturePackType, polar_to_offset, offset_to_polar, MAX_TEXT_OUTLINES, MAX_TEXT_SHADOWS, MAX_GRADIENT_STOPS, MAX_TEXT_OUTLINE_WIDTH, MAX_TEXT_SHADOW_DISTANCE, MAX_TEXT_SHADOW_BLUR, TEXT_TEXTURE_SCALE_RANGE, MAX_TEXTURE_CELLS, TextGlow
, TextBloom, MAX_BLOOM_RADIUS, MAX_BLOOM_DIR, MAX_GLOW_INTENSITY, GLOW_FALLOFF_RANGE, TextTransform, NORMAL_WEIGHT, TEXT_WEIGHT_RANGE, MAX_LETTER_SPACING, MAX_GLOW_RADIUS, TEXT_SOURCE, text_raster_scale, text_step_up, MAX_TEXT_SCALE, MIN_TEXT_SCALE,
    is_image_source, is_sticker_source, STICKER_SOURCE_PREFIX, speed_in_range, speed_milli, IMAGE_EXTENSIONS, MAX_SPEED, MIN_SPEED, SPEED_SCALE, SUPPORTED_VERSION,
};
pub use render::{CensorRegion, ClipKey, DecoderSpec, RenderError};
pub use schedule::{
    follow_transform, lock_transform, frame_count, frame_time, layers_at_frame, empty_slots, ClipClock, Layer, LayerContent, Progress, SourceSample,
    PROGRESS_PPM_SCALE,
};
pub use clip_animation::{animation_effects, animation_has_per_unit, animation_max_scale, animation_unit_poses, preset_is_per_unit, check_curve, animation_pose, effects_with_animation, PresetEffect, animation_rotates, find_preset, is_pack_preset, pack_presets, preset_pose, set_pack_presets, PackPreset, PackPresets, PACK_PRESET_SEPARATOR, AnimationCurve, AnimationGroup, CurveKey, CurveProperty, Ease, PowerMode, StepPosition, AnimationPose, AnimationPreset, ANIMATION_PRESETS};
pub use per_unit::{check_per_unit, line_ranges, unit_ranges, PerUnit, RangeSelector, SelectorShape, TextUnit, UnitOrder};
pub use srt::{format_timestamp, parse_srt, strip_tags, write_srt, SrtCue, SrtDocument, SrtWarning, SrtWarningKind};
pub use frame_rate::FrameRate;
pub use speed_ramp::{RampPoint, RampPreset, SpeedRamp, MAX_RAMP_POINTS};
pub use time::{Time, TICKS_PER_SECOND};
pub use motion_path::{MotionPath, PathField, PathPreset};
pub use reframe::{auto_reframe, ReframeOptions};
pub use stabilize::{auto_zoom, ClipStabilize, PictureWarp, ZoomFit, DEFAULT_STABILIZE_SMOOTH, MAX_STABILIZE_SMOOTH, MAX_STABILIZE_ZOOM};
pub use tracking::{box_corners, follow_region, follow_region_quad, Follow, FollowPose, FrameMapping, MotionTrack, MotionTrackKind, Quad, RegionBox, TrackLink, TrackLock, TrackPoint, TrackSample, MAX_FOLLOW_OFFSET, MAX_FOLLOW_SMOOTH, MAX_LOCK_ZOOM, MIN_LOCK_ZOOM, MAX_QUAD_COORDINATE, MAX_TRACK_SAMPLES};
pub use audio_filter::{audio_filter_problems, AudioFilterProblem, check_filter_chain, check_filter_stage, is_known_audio_filter_id, is_pack_audio_filter, resolve_audio_filter, resolve_audio_filter_in, set_audio_filters, audio_filters, FilterCache, FilterChain, AudioFilters, VoiceProcessor, FilterStage, BUILTIN_AUDIO_FILTERS, MAX_FILTER_PREROLL, MAX_FILTER_STAGES, ROBOT_AUDIO_FILTER, VOICE_CHUNK, VOICE_CROSSFADE, AUDIO_FILTER_SEPARATOR};
pub use audio_wasm::{audio_plugin_failure, audio_plugin_failure_count,failed_audio_plugins, probe_audio_plugin, check_control_fields, check_controls, is_wasm_module_name, WasmControl, load_wasm_module, take_audio_plugin_errors, WasmModule, WasmParam, WasmPlugin, WasmSlot, MAX_WASM_MODULE_BYTES, WASM_ABI_VERSION};
pub use validate::{text_style_problems, validate, AcceptAll, Resolver, TextStyleProblem, ValidationError};
