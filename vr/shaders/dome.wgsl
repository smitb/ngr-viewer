// One image tile (or the visible part of it), bent onto the dome.

struct Push {
    // Dome space to clip space.
    transform: mat4x4<f32>,
    // Tile corners on the image plane: left, bottom, right, top.
    plane: vec4<f32>,
    // Matching texture coordinates.
    uv: vec4<f32>,
    // Texture layer, brightness, dome radius, grid cells per side.
    params: vec4<f32>,
}
var<immediate> push: Push;

@group(0) @binding(0) var tiles: texture_2d_array<f32>;
@group(0) @binding(1) var tile_sampler: sampler;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) plane: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    var corners = array<vec2<u32>, 6>(
        vec2(0u, 0u), vec2(1u, 0u), vec2(1u, 1u),
        vec2(0u, 0u), vec2(1u, 1u), vec2(0u, 1u),
    );
    let n = u32(push.params.w);
    let cell = index / 6u;
    let t = vec2<f32>(vec2(cell % n, cell / n) + corners[index % 6u]) / f32(n);
    let p = mix(push.plane.xy, push.plane.zw, t);

    // Inverse stereographic projection; must match dome::to_direction.
    let r2 = dot(p, p);
    let direction = vec3(4.0 * p, r2 - 4.0) / (r2 + 4.0);

    var out: VertexOutput;
    out.position = push.transform * vec4(direction * push.params.z, 1.0);
    out.uv = mix(push.uv.xy, push.uv.zw, t);
    out.plane = p;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let color = textureSample(tiles, tile_sampler, in.uv, i32(push.params.x)).rgb;
    // Fade to black behind you; the limits match dome::FADE_START and dome::MAX_PLANE.
    let fade = 1.0 - smoothstep(3.5, 5.5, length(in.plane));
    return vec4(color * fade * push.params.y, 1.0);
}
