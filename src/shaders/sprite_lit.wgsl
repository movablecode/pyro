// sprite_lit.wgsl — Textured quad + shader-based lighting (tint, gain, ambient, alpha)
// Replaces CPU apply_light_pixmap full-image copies when the optional `gpu` feature is enabled.

struct SpriteUniforms {
    // dst_rect: (x0, y0, x1, y1) in normalized device coordinates [-1, 1]
    dst_rect: vec4<f32>,
    // uv_rect: (u0, v0, u1, v1) for sprite-sheet / camera viewport cropping
    uv_rect: vec4<f32>,
    // light_tint: rgb multiplier, a = alpha opacity
    light_tint: vec4<f32>,
    // light_params: x = gain, y = ambient, z = reserved, w = reserved
    light_params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: SpriteUniforms;

@group(1) @binding(0)
var t_sprite: texture_2d<f32>;
@group(1) @binding(1)
var s_sprite: sampler;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VertexOut {
    // Triangle strip quad (4 vertices: TL, TR, BL, BR)
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0)
    );
    let c = corners[vid];
    let x = mix(u.dst_rect.x, u.dst_rect.z, c.x);
    let y = mix(u.dst_rect.y, u.dst_rect.w, c.y);
    let uv = vec2<f32>(
        mix(u.uv_rect.x, u.uv_rect.z, c.x),
        mix(u.uv_rect.y, u.uv_rect.w, c.y)
    );
    var out: VertexOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = uv;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let tex = textureSample(t_sprite, s_sprite, in.uv);
    let gain = u.light_params.x;
    let ambient = u.light_params.y;
    let alpha = u.light_tint.a;
    // Apply tint + gain + ambient directly on GPU (no CPU full-pixmap copy).
    let lit_rgb = clamp(tex.rgb * (u.light_tint.rgb * gain + vec3<f32>(ambient)), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(lit_rgb, tex.a * alpha);
}
