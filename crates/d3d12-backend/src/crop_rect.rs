//! The built-in package that cuts a placed picture to a rectangle of the frame (`Clip::crop`):
//! what falls outside is transparent, the edge pixels keep the part of them inside. Built in
//! memory, as the alpha packages are, because it is part of how the compositor works.

use std::sync::Arc;

use gpufx_core::{Effect, GpuContext};

use crate::alpha_merge::effect_of;

const MANIFEST: &str = r#"{
  "api": 1,
  "id": "io.github.tqk2811.editor-crop-rect",
  "name": "Crop rectangle",
  "used_for": ["gpufx"],
  "version": "1.0.0",
  "description": "Keeps the input inside a rectangle of the frame, in premultiplied colours on transparent.",
  "inputs": [{ "name": "picture" }],
  "params": [
    { "name": "x", "type": "float", "default": 0, "min": -8, "max": 8 },
    { "name": "y", "type": "float", "default": 0, "min": -8, "max": 8 },
    { "name": "width", "type": "float", "default": 1, "min": 0, "max": 16 },
    { "name": "height", "type": "float", "default": 1, "min": 0, "max": 16 },
    { "name": "premultiplied", "type": "float", "default": 1, "min": 0, "max": 1 }
  ],
  "groups": [{ "passes": [{ "shader": "shaders/main.wgsl" }] }]
}"#;

const SHADER: &str = r#"@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3u) {
    if (!gpufx_in_bounds(id)) { return; }
    let low = vec2f(params.x, params.y) * globals.size;
    let high = (vec2f(params.x, params.y) + vec2f(params.width, params.height)) * globals.size;
    let p = vec2f(id.xy);
    // How much of the pixel square lies inside the rectangle, so a cut between pixels is smooth.
    let span = clamp(min(p + 1.0, high) - max(p, low), vec2f(0.0), vec2f(1.0));
    let coverage = span.x * span.y;
    if (coverage <= 0.0) {
        gpufx_write(id, vec4f(0.0));
        return;
    }
    var colour = textureLoad(picture, vec2i(id.xy), 0);
    if (params.premultiplied < 0.5) {
        colour = vec4f(colour.rgb * colour.a, colour.a);
    }
    gpufx_write(id, colour * coverage);
}
"#;

/// Takes one picture; writes the part of it inside the rectangle, premultiplied, on transparent.
pub(crate) fn crop_rect_effect(context: &Arc<GpuContext>) -> Result<Effect, String> {
    effect_of(context, MANIFEST, SHADER)
}
