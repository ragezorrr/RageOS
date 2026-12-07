//! Custom GLES2 shaders and multi-pass FBO Kawase Blur pipeline for RageOS.

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                surface::WaylandSurfaceRenderElement, Element, Id, Kind, RenderElement,
            },
            gles::{
                GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture,
                Uniform, UniformName, UniformType,
            },
            utils::{CommitCounter, DamageSet, OpaqueRegions},
            Bind, Frame, Offscreen, Renderer, Texture,
        },
    },
    desktop::space::SpaceRenderElements,
    utils::{Buffer as BufferCoord, Logical, Physical, Rectangle, Scale, Size, Transform},
};

/// Fullscreen RageOS smooth gradient + radial aurora wallpaper shader.
pub const WALLPAPER_FRAG: &str = r#"
precision mediump float;

varying vec2 v_coords;

uniform vec2 size;
uniform float alpha;
uniform float u_dark;
uniform float u_preset;

void main() {
    vec2 uv = v_coords;

    vec3 top_col;
    vec3 mid_col;
    vec3 bot_col;
    vec3 glow_col;

    if (u_preset < 0.5) {
        // Aurora: royal blue -> vibrant cerulean -> cyan-teal with soft violet aura
        top_col = vec3(0.11, 0.21, 0.54);
        mid_col = vec3(0.20, 0.47, 1.00);
        bot_col = vec3(0.35, 0.78, 0.98);
        glow_col = vec3(0.69, 0.32, 0.87);
    } else if (u_preset < 1.5) {
        // Dusk
        top_col = vec3(0.08, 0.10, 0.20);
        mid_col = vec3(0.24, 0.20, 0.55);
        bot_col = vec3(0.92, 0.30, 0.60);
        glow_col = vec3(0.98, 0.58, 0.28);
    } else {
        // Ocean
        top_col = vec3(0.06, 0.11, 0.20);
        mid_col = vec3(0.02, 0.52, 0.78);
        bot_col = vec3(0.20, 0.83, 0.60);
        glow_col = vec3(0.35, 0.78, 0.98);
    }

    float diag = clamp(uv.x * 0.45 + uv.y * 0.55, 0.0, 1.0);
    vec3 col = mix(top_col, mid_col, smoothstep(0.0, 0.55, diag));
    col = mix(col, bot_col, smoothstep(0.45, 1.0, diag));

    float d1 = length(uv - vec2(0.75, 0.25));
    col = mix(col, glow_col, 0.42 * exp(-d1 * d1 * 5.2));

    float d2 = length(uv - vec2(0.22, 0.78));
    col += vec3(0.18, 0.32, 0.55) * (0.28 * exp(-d2 * d2 * 4.5));

    // Dark-mode subtle dimming matching desktop theme
    col *= mix(1.0, 0.56, u_dark);

    gl_FragColor = vec4(col, 1.0) * alpha;
}
"#;

/// Fallback SDF continuous-superellipse (`x^3 + y^3 = 1`) rounded glass shader.
pub const ROUNDED_GLASS_FRAG: &str = r#"
precision mediump float;

varying vec2 v_coords;

uniform vec2 size;
uniform float alpha;
uniform vec4 u_bg_color;
uniform vec4 u_border_color;
uniform float u_radius;
uniform float u_border_width;

float superellipse_box_sdf(vec2 p, vec2 half_size, float r) {
    float min_half = min(half_size.x, half_size.y);
    if (r >= min_half - 0.5) {
        float cr = clamp(r, 0.0, min_half);
        vec2 edge = abs(p) - half_size + vec2(cr);
        return length(max(edge, 0.0)) + min(max(edge.x, edge.y), 0.0) - cr;
    }
    vec2 rx = clamp(vec2(r * 1.5), vec2(0.0), half_size);
    vec2 edge = abs(p) - half_size;
    vec2 d = edge + rx;
    if (min(rx.x, rx.y) <= 0.001 || min(d.x, d.y) <= 0.0) {
        return max(edge.x, edge.y);
    }
    vec2 q = d / rx;
    vec2 q2 = q * q;
    float l = pow(max(dot(q2, q), 1e-6), 1.0 / 3.0);
    float grad = max(length(q2 / rx), 1e-5);
    return (l - 1.0) * l * l / grad;
}

void main() {
    vec2 px = v_coords * size;
    vec2 half_size = size * 0.5;
    float dist = superellipse_box_sdf(px - half_size, half_size, u_radius);

    float outer_mask = 1.0 - smoothstep(-0.75, 0.75, dist);
    float inner_mask = 1.0 - smoothstep(-0.75, 0.75, dist + u_border_width);

    float border_mix = clamp(outer_mask - inner_mask, 0.0, 1.0);
    vec3 rgb = mix(u_bg_color.rgb, u_border_color.rgb, border_mix * u_border_color.a);
    float a = max(u_bg_color.a, u_border_color.a * border_mix) * outer_mask * alpha;

    gl_FragColor = vec4(rgb * a, a);
}
"#;

/// 5-tap Kawase blur texture shader for offscreen FBO passes.
pub const KAWASE_BLUR_TEX_FRAG: &str = r#"
//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;
uniform vec2 u_texel_size;
uniform float u_offset;

void main() {
    vec2 d = u_texel_size * (u_offset + 0.5);
    vec4 sum = texture2D(tex, v_coords) * 4.0;
    sum += texture2D(tex, v_coords + vec2(-d.x, -d.y));
    sum += texture2D(tex, v_coords + vec2( d.x, -d.y));
    sum += texture2D(tex, v_coords + vec2(-d.x,  d.y));
    sum += texture2D(tex, v_coords + vec2( d.x,  d.y));
    gl_FragColor = (sum / 8.0) * alpha;
}
"#;

/// Frosted-glass texture shader with continuous superellipse (`x^3 + y^3 = 1`) corners.
pub const FROSTED_PANEL_TEX_FRAG: &str = r#"
//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

uniform vec4 u_uv_rect;
uniform vec2 u_panel_size;
uniform vec4 u_bg_color;
uniform vec4 u_border_color;
uniform float u_radius;
uniform float u_border_width;
uniform vec4 u_glass_params; // (bevel_px, displacement_px, saturation, rim_strength)
uniform vec4 u_lens_params;  // (dome_zoom, bend_scale, dispersion_scale, rim_lift)
uniform vec4 u_pointer_local; // (local_px_x, local_px_y, hover_strength, press_strength)

float superellipse_box_sdf(vec2 p, vec2 half_size, float r) {
    float min_half = min(half_size.x, half_size.y);
    if (r >= min_half - 0.5) {
        float cr = clamp(r, 0.0, min_half);
        vec2 edge = abs(p) - half_size + vec2(cr);
        return length(max(edge, 0.0)) + min(max(edge.x, edge.y), 0.0) - cr;
    }
    vec2 rx = clamp(vec2(r * 1.5), vec2(0.0), half_size);
    vec2 edge = abs(p) - half_size;
    vec2 d = edge + rx;
    if (min(rx.x, rx.y) <= 0.001 || min(d.x, d.y) <= 0.0) {
        return max(edge.x, edge.y);
    }
    vec2 q = d / rx;
    vec2 q2 = q * q;
    float l = pow(max(dot(q2, q), 1e-6), 1.0 / 3.0);
    float grad = max(length(q2 / rx), 1e-5);
    return (l - 1.0) * l * l / grad;
}

vec2 sdf_normal(vec2 p, vec2 half_size, float r) {
    float eps = 1.0;
    float dx = superellipse_box_sdf(p + vec2(eps, 0.0), half_size, r)
             - superellipse_box_sdf(p - vec2(eps, 0.0), half_size, r);
    float dy = superellipse_box_sdf(p + vec2(0.0, eps), half_size, r)
             - superellipse_box_sdf(p - vec2(0.0, eps), half_size, r);
    vec2 g = vec2(dx, dy);
    float l = length(g);
    return l > 1e-4 ? g / l : vec2(0.0, -1.0);
}

vec3 sample_rgss(vec2 uv, vec2 rgss_step) {
    vec3 s0 = texture2D(tex, clamp(uv + vec2( 0.375, -0.125) * rgss_step, vec2(0.002), vec2(0.998))).rgb;
    vec3 s1 = texture2D(tex, clamp(uv + vec2( 0.125,  0.375) * rgss_step, vec2(0.002), vec2(0.998))).rgb;
    vec3 s2 = texture2D(tex, clamp(uv + vec2(-0.375,  0.125) * rgss_step, vec2(0.002), vec2(0.998))).rgb;
    vec3 s3 = texture2D(tex, clamp(uv + vec2(-0.125, -0.375) * rgss_step, vec2(0.002), vec2(0.998))).rgb;
    return (s0 + s1 + s2 + s3) * 0.25;
}

void main() {
    vec2 panel_uv = clamp((v_coords - u_uv_rect.xy) / max(u_uv_rect.zw, vec2(0.0001)), 0.0, 1.0);
    vec2 px = panel_uv * u_panel_size;
    vec2 half_size = u_panel_size * 0.5;
    vec2 rel = px - half_size;
    float dist = superellipse_box_sdf(rel, half_size, u_radius);

    float outer_mask = 1.0 - smoothstep(-0.6, 0.6, dist);
    float inner_mask = 1.0 - smoothstep(-0.6, 0.6, dist + u_border_width);
    float border_mix = clamp(outer_mask - inner_mask, 0.0, 1.0);

    vec2 out_size = max(u_panel_size / max(u_uv_rect.zw, vec2(0.0001)), vec2(1.0));
    float depth = max(-dist, 0.0);
    float bevel = u_glass_params.x;
    float disp_px = u_glass_params.y;
    float sat = u_glass_params.z;
    float rim_strength = clamp(u_glass_params.w + u_lens_params.w * 0.22, 0.0, 1.35);
    float dome_zoom = max(u_lens_params.x, 0.5);
    float bend_scale = u_lens_params.y;
    float disp_scale = max(u_lens_params.z, 0.0);

    vec3 blurred;
    vec2 nrm = vec2(0.0, -1.0);
    float band = clamp(bevel > 0.5 ? bevel : u_radius, 1.0, min(half_size.x, half_size.y));
    if ((bevel > 0.5 || abs(dome_zoom - 1.0) > 0.002) && dist < 1.0) {
        nrm = sdf_normal(rel, half_size, u_radius);
        vec2 duv = vec2(0.0);
        float pull = 0.0;
        if (bevel > 0.5) {
            // Circular-arc optical bevel profile: smooth curvature concentrated along outer lip
            float x_bev = clamp(depth / max(band, 1.0), 0.0, 1.0);
            pull = disp_px * bend_scale * (1.0 - sqrt(max(0.0, (2.0 - x_bev) * x_bev)));
            float reach = min(half_size.x, half_size.y) * 0.65;
            pull = min(pull, reach);
            duv = -nrm * (pull / out_size);
        }
        float dome_t = smoothstep(0.0, max(band * 0.45, 5.0), depth);
        vec2 zoom_duv = rel * ((1.0 / dome_zoom) - 1.0) * dome_t / out_size;
        vec2 base_uv = clamp(v_coords + duv + zoom_duv, vec2(0.002), vec2(0.998));
        vec2 spread = (duv + zoom_duv * 0.20) * (0.045 * disp_scale);
        float spread_px = length(spread * out_size);
        if (spread_px < 0.25) {
            vec2 step_uv = vec2(0.45) / out_size;
            blurred = sample_rgss(base_uv, step_uv);
        } else {
            // 7-tap spectral dispersion sampling along refracted ray
            vec2 soft_step = vec2(clamp(spread_px * 0.35, 0.55, 1.75)) / out_size;
            vec3 a = sample_rgss(base_uv + spread, soft_step);
            vec3 b = sample_rgss(base_uv + spread * 0.6667, soft_step);
            vec3 c = sample_rgss(base_uv + spread * 0.3333, soft_step);
            vec3 d = sample_rgss(base_uv, soft_step);
            vec3 e = sample_rgss(base_uv - spread * 0.3333, soft_step);
            vec3 f = sample_rgss(base_uv - spread * 0.6667, soft_step);
            vec3 g = sample_rgss(base_uv - spread, soft_step);
            blurred = vec3(
                (a.r + b.r * 0.6667 + c.r * 0.3333) * 0.5,
                (b.g * 0.3333 + c.g * 0.6667 + d.g + e.g * 0.6667 + f.g * 0.3333) / 3.0,
                (e.b * 0.3333 + f.b * 0.6667 + g.b) * 0.5
            );
        }
    } else {
        blurred = texture2D(tex, clamp(v_coords, vec2(0.002), vec2(0.998))).rgb;
    }

    float opt_gain = 1.0 + 0.055 * clamp(u_lens_params.w, 0.0, 1.5);
    blurred = min(blurred * opt_gain, vec3(1.0));
    float luma = dot(blurred, vec3(0.2126, 0.7152, 0.0722));
    blurred = clamp(mix(vec3(luma), blurred, sat), vec3(0.0), vec3(1.0));

    vec3 frosted;
    if (bevel > 0.5) {
        // Optical color transmission + backdrop-adaptive frost wash so readable popups stay
        // crisp over contrasting app windows while Clear glass remains crystal-transparent.
        float panel_mask = smoothstep(0.24, 0.34, u_bg_color.a);
        float tint_luma = dot(u_bg_color.rgb, vec3(0.2126, 0.7152, 0.0722));
        float dark_under_light = clamp((0.72 - luma) / 0.72, 0.0, 1.0);
        float light_under_dark = clamp((luma - 0.32) / 0.68, 0.0, 1.0);
        float mismatch = tint_luma > 0.5 ? dark_under_light : light_under_dark;
        float adapt = mismatch * panel_mask;
        float trans_w = u_bg_color.a * (0.55 + (tint_luma > 0.5 ? 0.0 : 0.35 * adapt));
        vec3 trans = mix(vec3(1.0), clamp(u_bg_color.rgb * 1.16 + vec3(0.08), vec3(0.0), vec3(1.0)), trans_w);
        float target_mix = tint_luma > 0.5 ? 0.78 : 0.74;
        float wash_w = mix(u_bg_color.a * 0.78, target_mix, adapt);
        frosted = mix(blurred * trans, u_bg_color.rgb, wash_w);
    } else {
        frosted = mix(blurred, u_bg_color.rgb, u_bg_color.a);
    }

    if (rim_strength > 0.01 && dist < 1.0) {
        // Dual-direction crystal rim: sharp 1px specular key/fill + soft bevel glow
        float key = clamp(dot(nrm, vec2(-0.7071, -0.7071)), 0.0, 1.0);
        float fill = clamp(dot(nrm, vec2(0.7071, 0.7071)), 0.0, 1.0);
        float dir = 0.28 + 0.72 * max(key, 0.65 * fill);
        float line = clamp(1.0 + dist / 1.35, 0.0, 1.0);
        float sharp = pow(line, 1.55);
        float glow = clamp(1.0 + dist / max(band * 0.85, 8.0), 0.0, 1.0);
        float headroom = 1.0 - smoothstep(0.95, 1.0, dot(frosted, vec3(0.2126, 0.7152, 0.0722))) * 0.65;
        float lit = clamp(rim_strength * 0.52 * dir * headroom * max(sharp, 0.38 * glow * glow), 0.0, 0.90);
        frosted = frosted + (vec3(1.0) - frosted) * lit;

        // Interactive pointer-tracked radial sheen + local rim highlight
        if (u_pointer_local.z > 0.01) {
            float ptr_r = max(min(u_panel_size.x, u_panel_size.y) * 0.85, 44.0);
            float d_ptr = length(px - u_pointer_local.xy) / ptr_r;
            float falloff = exp(-d_ptr * d_ptr * 2.1);
            float spot = falloff * (0.14 * u_pointer_local.z + 0.16 * u_pointer_local.w);
            float rim_boost = exp(-d_ptr * d_ptr * 3.0) * (0.28 * u_pointer_local.z + 0.25 * u_pointer_local.w) * sharp;
            frosted = frosted + (vec3(1.0) - frosted) * clamp(spot + rim_boost, 0.0, 0.55);
        }

        // Subtle outer contrast kiss so bright glass stays crisp on light wallpapers
        if (bevel > 0.5 && u_border_width <= 0.05) {
            float edge_kiss = smoothstep(-1.1, 0.0, dist) * (1.0 - smoothstep(0.0, 0.6, dist));
            frosted = mix(frosted, vec3(0.0), edge_kiss * 0.12);
        }
    }

    vec3 final_rgb = u_border_width > 0.05 && u_border_color.a > 0.01
        ? mix(frosted, u_border_color.rgb, border_mix * u_border_color.a)
        : frosted;
    gl_FragColor = vec4(final_rgb * outer_mask, outer_mask) * alpha;
}
"#;

/// 3-lobe Gaussian-style SDF drop shadow shader (wide ambient + narrow key + crisp 1.5px contact shadow).
pub const DROP_SHADOW_FRAG: &str = r#"
precision mediump float;

varying vec2 v_coords;

uniform vec2 size;
uniform float alpha;
uniform float u_radius;
uniform float u_spread;
uniform float u_opacity;
uniform float u_contact;

float superellipse_box_sdf(vec2 p, vec2 half_size, float r) {
    float min_half = min(half_size.x, half_size.y);
    if (r >= min_half - 0.5) {
        float cr = clamp(r, 0.0, min_half);
        vec2 edge = abs(p) - half_size + vec2(cr);
        return length(max(edge, 0.0)) + min(max(edge.x, edge.y), 0.0) - cr;
    }
    vec2 rx = clamp(vec2(r * 1.5), vec2(0.0), half_size);
    vec2 edge = abs(p) - half_size;
    vec2 d = edge + rx;
    if (min(rx.x, rx.y) <= 0.001 || min(d.x, d.y) <= 0.0) {
        return max(edge.x, edge.y);
    }
    vec2 q = d / rx;
    vec2 q2 = q * q;
    float l = pow(max(dot(q2, q), 1e-6), 1.0 / 3.0);
    float grad = max(length(q2 / rx), 1e-5);
    return (l - 1.0) * l * l / grad;
}

void main() {
    vec2 px = v_coords * size;
    vec2 half_size = max(size * 0.5 - vec2(u_spread), vec2(1.0));
    vec2 rel = px - size * 0.5;

    // Wide ambient lobe (centered inside padded bbox; vertical drop already applied by expand_rect)
    float d_wide = superellipse_box_sdf(rel, half_size, u_radius);
    float s_wide = max(u_spread * 0.42, 3.0);
    float w_norm = clamp(d_wide / s_wide, -0.5, 4.0);
    float wide = exp(-max(w_norm, 0.0) * max(w_norm, 0.0) * 1.35) * smoothstep(u_spread, -2.0, d_wide);

    // Mid narrow lobe
    float d_mid = superellipse_box_sdf(rel - vec2(0.0, -2.0), half_size, u_radius);
    float s_mid = max(u_spread * 0.18, 2.0);
    float m_norm = clamp(d_mid / s_mid, -0.5, 4.0);
    float mid = exp(-max(m_norm, 0.0) * max(m_norm, 0.0) * 1.7) * smoothstep(s_mid * 2.2, -1.0, d_mid);

    // Crisp 1.5px contact shadow hugging the caster perimeter
    float d_contact = superellipse_box_sdf(rel - vec2(0.0, -4.0), half_size, u_radius);
    float contact = (1.0 - smoothstep(-1.0, 2.5, d_contact)) * u_contact;

    float shadow_a = clamp(wide * 0.55 + mid * 0.38 + contact * 0.40, 0.0, 1.0) * u_opacity * alpha;
    gl_FragColor = vec4(0.0, 0.0, 0.0, shadow_a);
}
"#;

/// Fullscreen warm amber veil overlay for Night Color mode (premultiplied alpha).
pub const NIGHT_COLOR_FRAG: &str = r#"
precision mediump float;
uniform float alpha;
uniform float u_strength;

void main() {
    float a = clamp(u_strength, 0.0, 1.0) * 0.22 * alpha;
    gl_FragColor = vec4(1.0 * a, 0.60 * a, 0.20 * a, a);
}
"#;

/// Fullscreen GPU-accelerated screenshot selection veil, rule-of-thirds grid, borders, L-corners, and resize handles.
pub const SCREENSHOT_VEIL_FRAG: &str = r#"
precision highp float;

varying vec2 v_coords;

uniform vec2 size;
uniform float alpha;
uniform vec4 u_sel_rect;
uniform vec2 u_pointer;
uniform vec4 u_accent;
uniform vec4 u_flags;

vec4 blend_over(vec4 dst, vec4 src) {
    float sa = clamp(src.a, 0.0, 1.0);
    return vec4(src.rgb * sa + dst.rgb * (1.0 - sa), sa + dst.a * (1.0 - sa));
}

float round_box_sdf(vec2 p, vec2 half_size, float r) {
    float cr = clamp(r, 0.0, min(half_size.x, half_size.y));
    vec2 edge = abs(p) - half_size + vec2(cr);
    return length(max(edge, 0.0)) + min(max(edge.x, edge.y), 0.0) - cr;
}

vec4 draw_handle(vec4 acc, vec2 px, vec2 center, float hovered, vec3 accent_rgb) {
    float rad = hovered > 0.5 ? 5.8 : 4.8;
    float d = length(px - center) - rad;
    float sh = (1.0 - smoothstep(0.5, 1.8, d)) * 0.43;
    acc = blend_over(acc, vec4(0.0, 0.0, 0.0, sh));
    float fill_a = 1.0 - smoothstep(-0.7, 0.5, d);
    float ring_t = 1.0 - smoothstep(0.7, 1.5, abs(d + 0.6));
    vec3 hcol = mix(vec3(1.0), accent_rgb, ring_t);
    return blend_over(acc, vec4(hcol, fill_a));
}

void main() {
    vec2 px = v_coords * size;

    if (u_sel_rect.z <= 0.5 || u_sel_rect.w <= 0.5) {
        vec4 col = vec4(8.0 / 255.0 * 0.4235, 10.0 / 255.0 * 0.4235, 18.0 / 255.0 * 0.4235, 0.4235);
        if (u_flags.z > 0.5 && u_pointer.x >= 0.0 && u_pointer.y >= 0.0) {
            float cross_m = max(
                step(abs(px.x - u_pointer.x), 0.5),
                step(abs(px.y - u_pointer.y), 0.5)
            );
            col = blend_over(col, vec4(1.0, 1.0, 1.0, 0.18 * cross_m));
        }
        gl_FragColor = col * alpha;
        return;
    }

    vec2 r_pos = u_sel_rect.xy;
    vec2 r_size = u_sel_rect.zw;
    float is_win = u_flags.x;
    float is_locked = u_flags.y;
    float show_thirds = u_flags.z;
    float hov_idx = u_flags.w;
    float radius = is_win > 0.5 ? 10.0 : 3.0;

    vec2 half_sz = r_size * 0.5;
    vec2 center = r_pos + half_sz;
    float d = round_box_sdf(px - center, half_sz, radius);

    float veil_a = 0.4941 * smoothstep(-0.5, 0.5, d);
    vec4 acc = vec4(8.0 / 255.0 * veil_a, 10.0 / 255.0 * veil_a, 18.0 / 255.0 * veil_a, veil_a);

    if (show_thirds > 0.5 && d < 0.0 && r_size.x >= 96.0 && r_size.y >= 96.0) {
        float t1x = r_pos.x + r_size.x / 3.0;
        float t2x = r_pos.x + r_size.x * 2.0 / 3.0;
        float t1y = r_pos.y + r_size.y / 3.0;
        float t2y = r_pos.y + r_size.y * 2.0 / 3.0;
        float on_x = max(step(abs(px.x - t1x), 0.5), step(abs(px.x - t2x), 0.5));
        float on_y = max(step(abs(px.y - t1y), 0.5), step(abs(px.y - t2y), 0.5));
        float inside_margin = step(2.0, min(px.x - r_pos.x, r_pos.x + r_size.x - px.x))
                            * step(2.0, min(px.y - r_pos.y, r_pos.y + r_size.y - px.y));
        acc = blend_over(acc, vec4(1.0, 1.0, 1.0, 0.22 * max(on_x, on_y) * inside_margin));
    }

    float outer_stroke = (1.0 - smoothstep(0.9, 2.1, abs(d - 0.8))) * 0.51;
    acc = blend_over(acc, vec4(0.0, 0.0, 0.0, outer_stroke));

    vec3 rim_col = is_win > 0.5 ? u_accent.rgb : vec3(0.95);
    float inner_stroke = 1.0 - smoothstep(0.6, 1.4, abs(d));
    acc = blend_over(acc, vec4(rim_col, inner_stroke));

    if (is_win < 0.5 && r_size.x >= 20.0 && r_size.y >= 20.0) {
        if (is_locked < 0.5 && show_thirds > 0.5) {
            float arm = min(14.0, min(r_size.x, r_size.y) * 0.35);
            vec2 right_bot = r_pos + r_size;
            float dx0 = px.x - r_pos.x;
            float dx1 = right_bot.x - px.x;
            float dy0 = px.y - r_pos.y;
            float dy1 = right_bot.y - px.y;
            float h_band = max(step(abs(dy0), 1.5), step(abs(dy1), 1.5))
                * max(step(0.0, dx0) * step(dx0, arm), step(0.0, dx1) * step(dx1, arm));
            float v_band = max(step(abs(dx0), 1.5), step(abs(dx1), 1.5))
                * max(step(0.0, dy0) * step(dy0, arm), step(0.0, dy1) * step(dy1, arm));
            acc = blend_over(acc, vec4(u_accent.rgb, max(h_band, v_band)));
        } else if (is_locked > 0.5) {
            acc = draw_handle(acc, px, r_pos, step(abs(hov_idx - 0.0), 0.2), u_accent.rgb);
            acc = draw_handle(acc, px, vec2(center.x, r_pos.y), step(abs(hov_idx - 1.0), 0.2), u_accent.rgb);
            acc = draw_handle(acc, px, vec2(r_pos.x + r_size.x, r_pos.y), step(abs(hov_idx - 2.0), 0.2), u_accent.rgb);
            acc = draw_handle(acc, px, vec2(r_pos.x, center.y), step(abs(hov_idx - 3.0), 0.2), u_accent.rgb);
            acc = draw_handle(acc, px, vec2(r_pos.x + r_size.x, center.y), step(abs(hov_idx - 4.0), 0.2), u_accent.rgb);
            acc = draw_handle(acc, px, vec2(r_pos.x, r_pos.y + r_size.y), step(abs(hov_idx - 5.0), 0.2), u_accent.rgb);
            acc = draw_handle(acc, px, vec2(center.x, r_pos.y + r_size.y), step(abs(hov_idx - 6.0), 0.2), u_accent.rgb);
            acc = draw_handle(acc, px, r_pos + r_size, step(abs(hov_idx - 7.0), 0.2), u_accent.rgb);
        }
    }

    gl_FragColor = acc * alpha;
}
"#;

/// Compiled shader programs owned by the shell renderer.
#[derive(Debug, Clone)]
pub struct ShellShaders {
    pub wallpaper: GlesPixelProgram,
    pub rounded_glass: GlesPixelProgram,
    pub drop_shadow: GlesPixelProgram,
    pub night_color: GlesPixelProgram,
    pub screenshot_veil: GlesPixelProgram,
    pub kawase_blur: GlesTexProgram,
    pub frosted_panel: GlesTexProgram,
}

impl ShellShaders {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let wallpaper = renderer.compile_custom_pixel_shader(
            WALLPAPER_FRAG,
            &[
                UniformName::new("u_dark", UniformType::_1f),
                UniformName::new("u_preset", UniformType::_1f),
            ],
        )?;
        let rounded_glass = renderer.compile_custom_pixel_shader(
            ROUNDED_GLASS_FRAG,
            &[
                UniformName::new("u_bg_color", UniformType::_4f),
                UniformName::new("u_border_color", UniformType::_4f),
                UniformName::new("u_radius", UniformType::_1f),
                UniformName::new("u_border_width", UniformType::_1f),
                UniformName::new("u_glass_params", UniformType::_4f),
            ],
        )?;
        let drop_shadow = renderer.compile_custom_pixel_shader(
            DROP_SHADOW_FRAG,
            &[
                UniformName::new("u_radius", UniformType::_1f),
                UniformName::new("u_spread", UniformType::_1f),
                UniformName::new("u_opacity", UniformType::_1f),
                UniformName::new("u_contact", UniformType::_1f),
            ],
        )?;
        let kawase_blur = renderer.compile_custom_texture_shader(
            KAWASE_BLUR_TEX_FRAG,
            &[
                UniformName::new("u_texel_size", UniformType::_2f),
                UniformName::new("u_offset", UniformType::_1f),
            ],
        )?;
        let frosted_panel = renderer.compile_custom_texture_shader(
            FROSTED_PANEL_TEX_FRAG,
            &[
                UniformName::new("u_uv_rect", UniformType::_4f),
                UniformName::new("u_panel_size", UniformType::_2f),
                UniformName::new("u_bg_color", UniformType::_4f),
                UniformName::new("u_border_color", UniformType::_4f),
                UniformName::new("u_radius", UniformType::_1f),
                UniformName::new("u_border_width", UniformType::_1f),
                UniformName::new("u_glass_params", UniformType::_4f),
                UniformName::new("u_lens_params", UniformType::_4f),
                UniformName::new("u_pointer_local", UniformType::_4f),
            ],
        )?;
        let night_color = renderer.compile_custom_pixel_shader(
            NIGHT_COLOR_FRAG,
            &[UniformName::new("u_strength", UniformType::_1f)],
        )?;
        let screenshot_veil = renderer.compile_custom_pixel_shader(
            SCREENSHOT_VEIL_FRAG,
            &[
                UniformName::new("u_sel_rect", UniformType::_4f),
                UniformName::new("u_pointer", UniformType::_2f),
                UniformName::new("u_accent", UniformType::_4f),
                UniformName::new("u_flags", UniformType::_4f),
            ],
        )?;
        Ok(Self {
            wallpaper,
            rounded_glass,
            drop_shadow,
            night_color,
            screenshot_veil,
            kawase_blur,
            frosted_panel,
        })
    }
}

/// Multi-tier offscreen Kawase FBO textures for crisp refractive Liquid Glass, medium panels, and deep overlays.
#[derive(Clone)]
pub struct BackdropTextures {
    pub clear: GlesTexture,
    pub crisp: GlesTexture,
    pub medium: GlesTexture,
    pub deep: GlesTexture,
}

/// Offscreen multi-tier ping-pong FBO pipeline generating clear-to-deep optical glass backdrops.
pub struct BlurPipeline {
    half_size: Size<i32, BufferCoord>,
    quarter_size: Size<i32, BufferCoord>,
    half_a: Option<GlesTexture>,
    half_b: Option<GlesTexture>,
    tex_a: Option<GlesTexture>,
    tex_b: Option<GlesTexture>,
    tex_med: Option<GlesTexture>,
}

impl Default for BlurPipeline {
    fn default() -> Self {
        Self {
            half_size: Size::from((0, 0)),
            quarter_size: Size::from((0, 0)),
            half_a: None,
            half_b: None,
            tex_a: None,
            tex_b: None,
            tex_med: None,
        }
    }
}

impl BlurPipeline {
    fn ensure_textures(
        &mut self,
        renderer: &mut GlesRenderer,
        output_size: Size<i32, Physical>,
    ) -> Result<(), GlesError> {
        let hw = (output_size.w / 2).max(16);
        let hh = (output_size.h / 2).max(16);
        let half_target = Size::from((hw, hh));
        if self.half_size != half_target || self.half_a.is_none() || self.half_b.is_none() {
            self.half_a = Some(renderer.create_buffer(Fourcc::Abgr8888, half_target)?);
            self.half_b = Some(renderer.create_buffer(Fourcc::Abgr8888, half_target)?);
            self.half_size = half_target;
        }

        let bw = (output_size.w / 4).max(16);
        let bh = (output_size.h / 4).max(16);
        let target = Size::from((bw, bh));
        if self.quarter_size != target
            || self.tex_a.is_none()
            || self.tex_b.is_none()
            || self.tex_med.is_none()
        {
            self.tex_a = Some(renderer.create_buffer(Fourcc::Abgr8888, target)?);
            self.tex_b = Some(renderer.create_buffer(Fourcc::Abgr8888, target)?);
            self.tex_med = Some(renderer.create_buffer(Fourcc::Abgr8888, target)?);
            self.quarter_size = target;
        }
        Ok(())
    }

    /// Captures wallpaper + mapped surfaces at half-res (clear optical glass) and builds crisp/medium/deep Kawase tiers
    /// only when an overlay/popup/toast/OSD needs them (or on initial allocation).
    #[allow(clippy::too_many_arguments)]
    pub fn update_backdrop<W: RenderElement<GlesRenderer>>(
        &mut self,
        renderer: &mut GlesRenderer,
        shaders: &ShellShaders,
        output_size: Size<i32, Physical>,
        output_scale: f64,
        wallpaper_elem: &W,
        space_elems: &[SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>],
        need_medium_deep: bool,
    ) -> Option<BackdropTextures> {
        let had_tiers = self.tex_med.is_some() && self.tex_a.is_some();
        if self.ensure_textures(renderer, output_size).is_err() {
            return None;
        }
        let build_tiers = need_medium_deep || !had_tiers;
        let hw = self.half_size.w;
        let hh = self.half_size.h;
        let half_phys = Size::from((hw, hh));
        let half_damage = [Rectangle::from_size(half_phys)];
        let eff_scale = Scale::from(if output_scale.is_finite() && output_scale > 0.05 {
            output_scale
        } else {
            1.0
        });

        // Pass 0: render wallpaper + open windows into half-res half_a
        {
            let half_a = self.half_a.as_mut()?;
            let Ok(mut target) = renderer.bind(half_a) else {
                return None;
            };
            let Ok(mut frame) = renderer.render(&mut target, half_phys, Transform::Normal) else {
                return None;
            };
            let dst = Rectangle::from_size(half_phys);
            let wp_src = wallpaper_elem.src();
            let _ = frame.clear([0.08, 0.12, 0.24, 1.0].into(), &half_damage);
            let _ = wallpaper_elem.draw(&mut frame, wp_src, dst, &half_damage, &[]);
            for elem in space_elems.iter().rev() {
                let full_geo = elem.geometry(eff_scale);
                let scaled_dst = scale_rect_to_backdrop(full_geo, output_size, half_phys);
                if scaled_dst.size.w > 0 && scaled_dst.size.h > 0 {
                    let local_dmg = [Rectangle::from_size(scaled_dst.size)];
                    let _ = elem.draw(&mut frame, elem.src(), scaled_dst, &local_dmg, &[]);
                }
            }
            let _ = frame.finish();
        }

        // Pass 1 (half-res): tight optical softening (offset = 0.42) keeping clear water/content detail for refraction
        let half_texel = [1.0 / hw as f32, 1.0 / hh as f32];
        let half_src = Rectangle::from_size(Size::<f64, BufferCoord>::from((hw as f64, hh as f64)));
        let half_dst = Rectangle::from_size(half_phys);
        {
            let half_a = self.half_a.as_ref()?;
            let half_b = self.half_b.as_mut()?;
            let Ok(mut target) = renderer.bind(half_b) else {
                return None;
            };
            let Ok(mut frame) = renderer.render(&mut target, half_phys, Transform::Normal) else {
                return None;
            };
            let _ = frame.render_texture_from_to(
                half_a,
                half_src,
                half_dst,
                &half_damage,
                &[],
                Transform::Normal,
                1.0,
                Some(&shaders.kawase_blur),
                &[
                    Uniform::new("u_texel_size", half_texel),
                    Uniform::new("u_offset", 0.22_f32),
                ],
            );
            let _ = frame.finish();
        }

        if !build_tiers {
            return Some(BackdropTextures {
                clear: self.half_a.clone()?,
                crisp: self.half_b.clone()?,
                medium: self.tex_med.clone()?,
                deep: self.tex_a.clone()?,
            });
        }

        // Quarter-res downsample -> Medium tier (2 passes [0.85, 1.35]) & Deep tier (+2 passes [2.25, 3.25])
        let bw = self.quarter_size.w;
        let bh = self.quarter_size.h;
        let blur_phys = Size::from((bw, bh));
        let full_damage = [Rectangle::from_size(blur_phys)];
        let texel = [1.0 / bw as f32, 1.0 / bh as f32];
        let src_buf = Rectangle::from_size(Size::<f64, BufferCoord>::from((bw as f64, bh as f64)));
        let dst_phys = Rectangle::from_size(blur_phys);

        // Downsample half_b -> tex_a
        {
            let half_b = self.half_b.as_ref()?;
            let tex_a = self.tex_a.as_mut()?;
            let Ok(mut target) = renderer.bind(tex_a) else {
                return None;
            };
            let Ok(mut frame) = renderer.render(&mut target, blur_phys, Transform::Normal) else {
                return None;
            };
            let _ = frame.render_texture_from_to(
                half_b,
                half_src,
                dst_phys,
                &full_damage,
                &[],
                Transform::Normal,
                1.0,
                None,
                &[],
            );
            let _ = frame.finish();
        }

        // Medium Pass 1: tex_a -> tex_b (0.85), Pass 2: tex_b -> tex_med (1.35)
        {
            let tex_a = self.tex_a.as_ref()?;
            let tex_b = self.tex_b.as_mut()?;
            let Ok(mut target) = renderer.bind(tex_b) else {
                return None;
            };
            let Ok(mut frame) = renderer.render(&mut target, blur_phys, Transform::Normal) else {
                return None;
            };
            let _ = frame.render_texture_from_to(
                tex_a,
                src_buf,
                dst_phys,
                &full_damage,
                &[],
                Transform::Normal,
                1.0,
                Some(&shaders.kawase_blur),
                &[
                    Uniform::new("u_texel_size", texel),
                    Uniform::new("u_offset", 0.85_f32),
                ],
            );
            let _ = frame.finish();
        }
        {
            let tex_b = self.tex_b.as_ref()?;
            let tex_med = self.tex_med.as_mut()?;
            let Ok(mut target) = renderer.bind(tex_med) else {
                return None;
            };
            let Ok(mut frame) = renderer.render(&mut target, blur_phys, Transform::Normal) else {
                return None;
            };
            let _ = frame.render_texture_from_to(
                tex_b,
                src_buf,
                dst_phys,
                &full_damage,
                &[],
                Transform::Normal,
                1.0,
                Some(&shaders.kawase_blur),
                &[
                    Uniform::new("u_texel_size", texel),
                    Uniform::new("u_offset", 1.35_f32),
                ],
            );
            let _ = frame.finish();
        }

        // Deep Pass 3: tex_med -> tex_b (2.25), Pass 4: tex_b -> tex_a (3.25)
        {
            let tex_med = self.tex_med.as_ref()?;
            let tex_b = self.tex_b.as_mut()?;
            let Ok(mut target) = renderer.bind(tex_b) else {
                return None;
            };
            let Ok(mut frame) = renderer.render(&mut target, blur_phys, Transform::Normal) else {
                return None;
            };
            let _ = frame.render_texture_from_to(
                tex_med,
                src_buf,
                dst_phys,
                &full_damage,
                &[],
                Transform::Normal,
                1.0,
                Some(&shaders.kawase_blur),
                &[
                    Uniform::new("u_texel_size", texel),
                    Uniform::new("u_offset", 2.25_f32),
                ],
            );
            let _ = frame.finish();
        }
        {
            let tex_b = self.tex_b.as_ref()?;
            let tex_a = self.tex_a.as_mut()?;
            let Ok(mut target) = renderer.bind(tex_a) else {
                return None;
            };
            let Ok(mut frame) = renderer.render(&mut target, blur_phys, Transform::Normal) else {
                return None;
            };
            let _ = frame.render_texture_from_to(
                tex_b,
                src_buf,
                dst_phys,
                &full_damage,
                &[],
                Transform::Normal,
                1.0,
                Some(&shaders.kawase_blur),
                &[
                    Uniform::new("u_texel_size", texel),
                    Uniform::new("u_offset", 3.25_f32),
                ],
            );
            let _ = frame.finish();
        }

        Some(BackdropTextures {
            clear: self.half_a.clone()?,
            crisp: self.half_b.clone()?,
            medium: self.tex_med.clone()?,
            deep: self.tex_a.clone()?,
        })
    }
}

/// Custom render element drawing a frosted-glass rounded panel sampling the blurred backdrop FBO.
#[derive(Debug, Clone)]
pub struct BlurredGlassElement {
    pub id: Id,
    pub commit: CommitCounter,
    pub area: Rectangle<i32, Logical>,
    pub output_size: Size<i32, Logical>,
    pub tex: GlesTexture,
    pub program: GlesTexProgram,
    pub bg_color: [f32; 4],
    pub border_color: [f32; 4],
    pub radius: f32,
    pub border_width: f32,
    pub glass_params: [f32; 4],
    pub lens_params: [f32; 4],
    pub pointer_local: [f32; 4],
    pub alpha: f32,
}

impl Element for BlurredGlassElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        let tex_sz = self.tex.size();
        let ow = self.output_size.w.max(1) as f64;
        let oh = self.output_size.h.max(1) as f64;
        Rectangle::new(
            (
                self.area.loc.x as f64 / ow * tex_sz.w as f64,
                self.area.loc.y as f64 / oh * tex_sz.h as f64,
            )
                .into(),
            (
                self.area.size.w as f64 / ow * tex_sz.w as f64,
                self.area.size.h as f64 / oh * tex_sz.h as f64,
            )
                .into(),
        )
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area.to_physical_precise_round(scale)
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        glass_damage_since(self.area, self.commit, scale, commit)
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for BlurredGlassElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let ow = self.output_size.w.max(1) as f32;
        let oh = self.output_size.h.max(1) as f32;
        let uv_rect = [
            self.area.loc.x as f32 / ow,
            self.area.loc.y as f32 / oh,
            self.area.size.w as f32 / ow,
            self.area.size.h as f32 / oh,
        ];
        let panel_size = [self.area.size.w as f32, self.area.size.h as f32];
        frame.render_texture_from_to(
            &self.tex,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            self.alpha.clamp(0.0, 1.0),
            Some(&self.program),
            &[
                Uniform::new("u_uv_rect", uv_rect),
                Uniform::new("u_panel_size", panel_size),
                Uniform::new("u_bg_color", self.bg_color),
                Uniform::new("u_border_color", self.border_color),
                Uniform::new("u_radius", self.radius),
                Uniform::new("u_border_width", self.border_width),
                Uniform::new("u_glass_params", self.glass_params),
                Uniform::new("u_lens_params", self.lens_params),
                Uniform::new("u_pointer_local", self.pointer_local),
            ],
        )
    }
}

/// Computes incremental damage for a `BlurredGlassElement` against the last presented commit counter.
pub(crate) fn glass_damage_since(
    area: Rectangle<i32, Logical>,
    element_commit: CommitCounter,
    scale: Scale<f64>,
    commit: Option<CommitCounter>,
) -> DamageSet<i32, Physical> {
    if commit == Some(element_commit) {
        DamageSet::default()
    } else {
        DamageSet::from_slice(&[Rectangle::from_size(
            area.size.to_physical_precise_round(scale),
        )])
    }
}

/// Scales a full-output physical element rect (both origin and size) into the offscreen backdrop target.
pub(crate) fn scale_rect_to_backdrop(
    full_geo: Rectangle<i32, Physical>,
    output_size: Size<i32, Physical>,
    target_size: Size<i32, Physical>,
) -> Rectangle<i32, Physical> {
    let sx = target_size.w as f64 / output_size.w.max(1) as f64;
    let sy = target_size.h as f64 / output_size.h.max(1) as f64;
    let x0 = (full_geo.loc.x as f64 * sx).round() as i32;
    let y0 = (full_geo.loc.y as f64 * sy).round() as i32;
    let x1 = ((full_geo.loc.x + full_geo.size.w) as f64 * sx).round() as i32;
    let y1 = ((full_geo.loc.y + full_geo.size.h) as f64 * sy).round() as i32;
    Rectangle::new((x0, y0).into(), ((x1 - x0).max(0), (y1 - y0).max(0)).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_matching_skips_redundant_damage_and_reports_changed_damage() {
        let mut c1 = CommitCounter::default();
        c1.increment();
        let mut c2 = CommitCounter::default();
        c2.increment();
        c2.increment();
        let area = Rectangle::new((0, 0).into(), (200, 80).into());
        let scale = Scale::from(1.0);

        assert!(glass_damage_since(area, c1, scale, Some(c1)).is_empty());
        assert_eq!(glass_damage_since(area, c1, scale, Some(c2)).len(), 1);
        assert_eq!(glass_damage_since(area, c1, scale, None).len(), 1);
    }

    #[test]
    fn scale_rect_to_backdrop_scales_both_origin_and_size() {
        let r1 = scale_rect_to_backdrop(
            Rectangle::new((48, 56).into(), (777, 480).into()),
            (1280, 800).into(),
            (640, 400).into(),
        );
        assert_eq!(r1, Rectangle::new((24, 28).into(), (389, 240).into()));

        let r2 = scale_rect_to_backdrop(
            Rectangle::new((200, 160).into(), (1600, 1000).into()),
            (3840, 2160).into(),
            (1920, 1080).into(),
        );
        assert_eq!(r2, Rectangle::new((100, 80).into(), (800, 500).into()));
    }
}
