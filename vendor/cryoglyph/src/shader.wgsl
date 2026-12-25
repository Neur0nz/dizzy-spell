struct VertexInput {
    @builtin(vertex_index) vertex_idx: u32,
    @location(0) pos: vec2<i32>,
    @location(1) dim: u32,
    @location(2) uv: u32,
    @location(3) color: u32,
    @location(4) content_type_with_srgb: u32,
    @location(5) depth: f32,
}

struct VertexOutput {
    @invariant @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) content_type: u32,
};

struct Params {
    screen_resolution: vec2<u32>,
    _pad: vec2<u32>,
};

@group(0) @binding(0)
var color_atlas_texture: texture_2d<f32>;

@group(0) @binding(1)
var mask_atlas_texture: texture_2d<f32>;

@group(0) @binding(2)
var atlas_sampler: sampler;

@group(1) @binding(0)
var<uniform> params: Params;

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    } else {
        return pow((c + 0.055) / 1.055, 2.4);
    }
}

// dizzy-spell patch (vendor/README.md): text's coverage is corrected for its colour as
// DirectWrite does it, by the numbers of iced_graphics's `text::glyph::Tone`, whose `corrected`
// is the same for the software renderer. From Windows Terminal, src/renderer/atlas/dwrite.hlsl,
// Copyright (c) Microsoft Corporation, MIT license.
override GAMMA_A: f32;
override GAMMA_B: f32;
override GAMMA_C: f32;
override GAMMA_D: f32;
override CONTRAST: f32;
override GREY_CONTRAST: f32;

// `light` is the text's colour, by channel or, for coverage that is the same for all, its luma.
fn text_coverage(coverage: vec3<f32>, light: vec3<f32>, luma: f32, asked: f32) -> vec3<f32> {
    let contrast = asked * saturate(4.0 * (0.75 - luma));
    let c = coverage * (contrast + 1.0) / (coverage * contrast + 1.0);
    let bent = (GAMMA_A * light + GAMMA_B) * c + (GAMMA_C * light + GAMMA_D);
    return c + c * (1.0 - c) * bent;
}

fn text_luma(rgb: vec3<f32>) -> f32 {
    return dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
}

@vertex
fn vs_main(in_vert: VertexInput) -> VertexOutput {
    var pos = in_vert.pos;
    let width = in_vert.dim & 0xffffu;
    let height = (in_vert.dim & 0xffff0000u) >> 16u;
    let color = in_vert.color;
    var uv = vec2<u32>(in_vert.uv & 0xffffu, (in_vert.uv & 0xffff0000u) >> 16u);
    let v = in_vert.vertex_idx;

    let corner_position = vec2<u32>(
        in_vert.vertex_idx & 1u,
        (in_vert.vertex_idx >> 1u) & 1u,
    );

    let corner_offset = vec2<u32>(width, height) * corner_position;

    uv = uv + corner_offset;
    pos = pos + vec2<i32>(corner_offset);

    var vert_output: VertexOutput;

    vert_output.position = vec4<f32>(
        2.0 * vec2<f32>(pos) / vec2<f32>(params.screen_resolution) - 1.0,
        in_vert.depth,
        1.0,
    );

    vert_output.position.y *= -1.0;

    let content_type = in_vert.content_type_with_srgb & 0xffffu;
    let srgb = (in_vert.content_type_with_srgb & 0xffff0000u) >> 16u;

    switch srgb {
        case 0u: {
            vert_output.color = vec4<f32>(
                f32((color & 0x00ff0000u) >> 16u) / 255.0,
                f32((color & 0x0000ff00u) >> 8u) / 255.0,
                f32(color & 0x000000ffu) / 255.0,
                f32((color & 0xff000000u) >> 24u) / 255.0,
            );
        }
        case 1u: {
            vert_output.color = vec4<f32>(
                srgb_to_linear(f32((color & 0x00ff0000u) >> 16u) / 255.0),
                srgb_to_linear(f32((color & 0x0000ff00u) >> 8u) / 255.0),
                srgb_to_linear(f32(color & 0x000000ffu) / 255.0),
                f32((color & 0xff000000u) >> 24u) / 255.0,
            );
        }
        default: {}
    }

    var dim: vec2<u32> = vec2(0u);
    switch content_type {
        case 0u, 2u: {
            dim = textureDimensions(color_atlas_texture);
            break;
        }
        case 1u: {
            dim = textureDimensions(mask_atlas_texture);
            break;
        }
        default: {}
    }

    vert_output.content_type = content_type;

    vert_output.uv = vec2<f32>(uv) / vec2<f32>(dim);

    return vert_output;
}

@fragment
fn fs_main(in_frag: VertexOutput) -> @location(0) vec4<f32> {
    return drawn(in_frag);
}

fn drawn(in_frag: VertexOutput) -> vec4<f32> {
    switch in_frag.content_type {
        case 0u: {
            // dizzy-spell patch: an emoji fades with its text.
            let color = textureSampleLevel(color_atlas_texture, atlas_sampler, in_frag.uv, 0.0);
            return vec4<f32>(color.rgb, color.a * in_frag.color.a);
        }
        case 1u: {
            let coverage = textureSampleLevel(mask_atlas_texture, atlas_sampler, in_frag.uv, 0.0).x;
            let luma = text_luma(in_frag.color.rgb);
            let covered = text_coverage(vec3<f32>(coverage), vec3<f32>(luma), luma, GREY_CONTRAST).x;
            return vec4<f32>(in_frag.color.rgb, in_frag.color.a * covered);
        }
        default: {
            return vec4<f32>(0.0);
        }
    }
}
