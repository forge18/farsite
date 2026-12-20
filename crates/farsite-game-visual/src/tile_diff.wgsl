// 64x64 tile temporal diff compute shader for `farsite-game-visual`.
// Evaluates adjacent (f[t-1] -> f[t]), anchor (f[anchor] -> f[t]), and 3-frame flicker
// (|f[t] - f[t-1]| > thresh && |f[t] - f[t-2]| < flicker_eps) directly on GPU memory,
// writing only 12 bytes per 64x64 tile into a compact storage buffer.

struct Params {
    width: u32,
    height: u32,
    tiles_x: u32,
    tiles_y: u32,
    roi_x0: u32,
    roi_y0: u32,
    roi_x1: u32,
    roi_y1: u32,
    delta_threshold: f32,
    flicker_epsilon: f32,
    has_prev2: u32,
    _pad: u32,
}

struct TileStat {
    adjacent_changed: atomic<u32>,
    anchor_changed: atomic<u32>,
    flicker_changed: atomic<u32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var tex_curr: texture_2d<f32>;
@group(0) @binding(2) var tex_prev1: texture_2d<f32>;
@group(0) @binding(3) var tex_prev2: texture_2d<f32>;
@group(0) @binding(4) var tex_anchor: texture_2d<f32>;
@group(0) @binding(5) var<storage, read_write> tiles: array<TileStat>;

fn perceptual_delta(a: vec4<f32>, b: vec4<f32>) -> f32 {
    let d = a.rgb - b.rgb;
    // YIQ-inspired perceptual luminance/chroma distance
    let y = 0.299 * d.r + 0.587 * d.g + 0.114 * d.b;
    let i = 0.596 * d.r - 0.274 * d.g - 0.322 * d.b;
    let q = 0.211 * d.r - 0.523 * d.g + 0.312 * d.b;
    return sqrt(y * y * 0.5053 + i * i * 0.299 + q * q * 0.1957);
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }
    if (gid.x < params.roi_x0 || gid.x >= params.roi_x1 || gid.y < params.roi_y0 || gid.y >= params.roi_y1) {
        return;
    }

    let coord = vec2<i32>(i32(gid.x), i32(gid.y));
    let curr = textureLoad(tex_curr, coord, 0);
    let prev1 = textureLoad(tex_prev1, coord, 0);
    let anchor = textureLoad(tex_anchor, coord, 0);

    let tile_idx = (gid.y / 64u) * params.tiles_x + (gid.x / 64u);

    let adj_d = perceptual_delta(curr, prev1);
    if (adj_d > params.delta_threshold) {
        atomicAdd(&tiles[tile_idx].adjacent_changed, 1u);
        if (params.has_prev2 != 0u) {
            let prev2 = textureLoad(tex_prev2, coord, 0);
            let prev2_d = perceptual_delta(curr, prev2);
            if (prev2_d < params.flicker_epsilon) {
                atomicAdd(&tiles[tile_idx].flicker_changed, 1u);
            }
        }
    }

    let anc_d = perceptual_delta(curr, anchor);
    if (anc_d > params.delta_threshold) {
        atomicAdd(&tiles[tile_idx].anchor_changed, 1u);
    }
}
