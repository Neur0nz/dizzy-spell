
// dizzy-spell patch: text smoothed by an LCD's stripes. Each channel of what is there is covered
// by an amount of its own, which the second colour carries (`BY_CHANNEL` in cache.rs).
struct Blended {
    @location(0) @blend_src(0) color: vec4<f32>,
    @location(0) @blend_src(1) covered: vec4<f32>,
}

@fragment
fn fs_stripes(in_frag: VertexOutput) -> Blended {
    if in_frag.content_type == 2u {
        let stripes = textureSampleLevel(color_atlas_texture, atlas_sampler, in_frag.uv, 0.0).rgb;
        let rgb = in_frag.color.rgb;
        let covered = in_frag.color.a * text_coverage(stripes, rgb, text_luma(rgb), CONTRAST);
        let alpha = max(covered.r, max(covered.g, covered.b));
        return Blended(vec4<f32>(in_frag.color.rgb * covered, alpha), vec4<f32>(covered, alpha));
    }

    let color = drawn(in_frag);
    return Blended(vec4<f32>(color.rgb * color.a, color.a), vec4<f32>(color.a));
}
