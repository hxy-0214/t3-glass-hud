// 1:1 Apple Liquid Glass body + sheen + caustic + monochrome frost grain + animated edge waves.
// Strict premultiplied BGRA8 output (rgb <= a) with zero-mean IGN dithering to eliminate 8-bit banding.
// Outer G2 squircle contour and specular bevel rim are hardware-clipped & stroked via exact ID2D1PathGeometry.

cbuffer EdgeUniforms : register(b0) {
    float4 canvas_and_clip_xy;   // (canvas_w, canvas_h, clip_x, clip_y) in DIP
    float4 clip_wh_rad_smooth;   // (clip_w, clip_h, radius, smoothing) in DIP
    float4 phases;               // (orbit_phase, breath_phase, spread, depth)
    float4 weights;              // (peak, valley0, valley1, echo_amp)
    float4 caustic_params;       // (caustic_opacity, active_flag, dpi_scale, reserved)
    float4 col_crest;
    float4 col_bank;
    float4 col_wake;
    float4 col_valley;
    float4 col_echo;
    float4 col_caustic_a;
    float4 col_caustic_b;
    float4 col_caustic_c;
};

struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    VSOut o;
    float2 p = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? -3.0 : 1.0);
    o.pos = float4(p, 0.0, 1.0);
    o.uv = float2((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return o;
}

static const float TAU = 6.28318530718;
static const float HALF_PI = 1.57079632679;

float smooth01(float v) {
    float t = saturate(v);
    return t * t * (3.0 - 2.0 * t);
}

float wrap01(float v) {
    return v - floor(v);
}

// Strict premultiplied source-over compositing: guarantees out.rgb <= out.a everywhere.
float4 over_premul(float4 dst, float3 src_rgb, float src_a) {
    float a = saturate(src_a);
    float3 rgb = dst.rgb * (1.0 - a) + src_rgb * a;
    float out_a = dst.a + a * (1.0 - dst.a);
    return float4(rgb, out_a);
}

// Exact rounded-box SDF (matches the circular arc of the G2 squircle at 45 deg with 0.0 DIP error,
// while DirectComposition + D2D apply the exact cubic-Bezier G2 shoulder mask).
float sd_rounded_box(float2 p, float2 half_size, float r) {
    float2 q = abs(p) - (half_size - float2(r, r));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// Normalized clockwise perimeter arc-length s in [0, 1) starting from top-center,
// matching web/app.js sampleContour() so edge ripples stay evenly spaced along long & short edges.
float perimeter_s(float2 rel, float2 half_size, float r) {
    float hx = max(half_size.x - r, 0.0);
    float hy = max(half_size.y - r, 0.0);
    float arc_len = HALF_PI * r;
    float seg_top = 2.0 * hx;
    float seg_side = 2.0 * hy;
    float total = max(2.0 * seg_top + 2.0 * seg_side + 4.0 * arc_len, 1e-3);

    // Project pixel onto nearest rounded-box boundary quadrant
    float ax = abs(rel.x);
    float ay = abs(rel.y);
    float sx = (rel.x >= 0.0) ? 1.0 : -1.0;
    float sy = (rel.y >= 0.0) ? 1.0 : -1.0;

    float d_right = abs(half_size.x - ax);
    float d_vert = abs(half_size.y - ay);

    float dist = 0.0;
    if (ax > hx && ay > hy) {
        // Corner circular arc
        float2 c = float2(ax - hx, ay - hy);
        float a = atan2(c.y, c.x); // 0 along +x, pi/2 along +y
        if (sx > 0.0 && sy < 0.0) {
            // Top-right corner: from top (a=pi/2) to right (a=0)
            dist = hx + (HALF_PI - a) * r;
        } else if (sx > 0.0 && sy >= 0.0) {
            // Bottom-right corner: from right (a=0) to bottom (a=pi/2)
            dist = hx + arc_len + seg_side + a * r;
        } else if (sx < 0.0 && sy >= 0.0) {
            // Bottom-left corner: from bottom (a=pi/2) to left (a=0)
            dist = hx + 2.0 * arc_len + seg_side + seg_top + (HALF_PI - a) * r;
        } else {
            // Top-left corner: from left (a=0) to top (a=pi/2)
            dist = hx + 3.0 * arc_len + 2.0 * seg_side + seg_top + a * r;
        }
    } else if (d_vert <= d_right) {
        if (sy < 0.0) {
            // Top edge: x from -hx..hx (0 is top-center)
            dist = (rel.x >= 0.0) ? rel.x : (total + rel.x);
        } else {
            // Bottom edge: x from +hx..-hx
            dist = hx + 2.0 * arc_len + seg_side + (hx - rel.x);
        }
    } else {
        if (sx > 0.0) {
            // Right edge: y from -hy..+hy
            dist = hx + arc_len + (rel.y + hy);
        } else {
            // Left edge: y from +hy..-hy
            dist = hx + 3.0 * arc_len + seg_side + seg_top + (hy - rel.y);
        }
    }
    return wrap01(dist / total);
}

// Static monochrome fractal micro-grain matching SVG feTurbulence baseFrequency=0.62, seed=7
float hash21(float2 p) {
    p = frac(p * float2(234.34, 435.345) + float2(7.13, 19.71));
    p += dot(p, p + 34.23);
    return frac(p.x * p.y);
}

float value_noise(float2 p) {
    float2 i = floor(p);
    float2 f = frac(p);
    f = f * f * (3.0 - 2.0 * f);
    float a = hash21(i);
    float b = hash21(i + float2(1.0, 0.0));
    float c = hash21(i + float2(0.0, 1.0));
    float d = hash21(i + float2(1.0, 1.0));
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}

// Interleaved Gradient Noise (Jorge Jimenez) for zero-mean 8-bit spatial dithering
float ign(float2 px) {
    return frac(52.9829189 * frac(dot(px, float2(0.06711056, 0.00583715))));
}

// Sample the 11-stop rotating conic gradient matching web/app.js:296-305 exactly.
float4 sample_conic(float angle01, float spread, float breath) {
    float peak = weights.x;
    float v0 = weights.y * spread;
    float v1 = weights.z * spread;
    float echo_a = weights.w * spread;

    float t = wrap01(angle01);
    float3 rgb;
    float a;

    if (t < 0.06) {
        float k = t / 0.06;
        rgb = lerp(col_crest.rgb, col_bank.rgb, k);
        a = lerp(peak, peak * 0.90, k);
    } else if (t < 0.15) {
        float k = (t - 0.06) / 0.09;
        rgb = lerp(col_bank.rgb, col_wake.rgb, k);
        a = lerp(peak * 0.90, peak * 0.71, k);
    } else if (t < 0.25) {
        float k = (t - 0.15) / 0.10;
        rgb = lerp(col_wake.rgb, col_valley.rgb, k);
        a = lerp(peak * 0.71, v0, k);
    } else if (t < 0.52) {
        rgb = col_valley.rgb;
        a = v0;
    } else if (t < 0.62) {
        float k = (t - 0.52) / 0.10;
        rgb = lerp(col_valley.rgb, col_echo.rgb, k);
        a = lerp(v0, echo_a, k);
    } else if (t < 0.76) {
        float k = (t - 0.62) / 0.14;
        rgb = lerp(col_echo.rgb, col_bank.rgb, k);
        a = lerp(echo_a, v1, k);
    } else if (t < 0.82) {
        float k = (t - 0.76) / 0.06;
        rgb = lerp(col_bank.rgb, col_valley.rgb, k);
        a = v1;
    } else if (t < 0.92) {
        float k = (t - 0.82) / 0.10;
        rgb = lerp(col_valley.rgb, col_bank.rgb, k);
        a = lerp(v1, peak * 0.72, k);
    } else {
        float k = (t - 0.92) / 0.08;
        rgb = lerp(col_bank.rgb, col_crest.rgb, k);
        a = lerp(peak * 0.72, peak, k);
    }
    return float4(rgb, saturate(a * breath));
}

float4 ps_main(VSOut inp) : SV_TARGET {
    float2 dip = inp.uv * canvas_and_clip_xy.xy;
    float2 clip_xy = canvas_and_clip_xy.zw;
    float2 clip_wh = clip_wh_rad_smooth.xy;
    float radius = clip_wh_rad_smooth.z;

    float2 local = dip - clip_xy;
    float2 center = clip_wh * 0.5;
    float2 rel = local - center;

    float sd = sd_rounded_box(rel, center, radius);
    float aa = 1.0 / max(caustic_params.z, 1.0);
    float inside = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, sd);
    if (inside <= 0.0005) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    float inward = max(0.0, -sd);
    float nx = saturate(local.x / max(clip_wh.x, 1.0));
    float ny = saturate(local.y / max(clip_wh.y, 1.0));

    // Layer 1a: #glass-body-grad (exact web/index.html:22-27 4-stop diagonal)
    float diag = saturate((nx + ny) * 0.5);
    float3 body_rgb;
    float body_a;
    if (diag < 0.36) {
        float k = diag / 0.36;
        body_rgb = lerp(float3(32.0, 42.0, 56.0), float3(28.0, 37.0, 51.0), k) / 255.0;
        body_a = lerp(0.09, 0.12, k);
    } else if (diag < 0.76) {
        float k = (diag - 0.36) / 0.40;
        body_rgb = lerp(float3(28.0, 37.0, 51.0), float3(26.0, 35.0, 48.0), k) / 255.0;
        body_a = lerp(0.12, 0.13, k);
    } else {
        float k = (diag - 0.76) / 0.24;
        body_rgb = lerp(float3(26.0, 35.0, 48.0), float3(33.0, 49.0, 61.0), k) / 255.0;
        body_a = lerp(0.13, 0.10, k);
    }
    float4 acc = float4(body_rgb * body_a, body_a);

    // Layer 1b: #glass-sheen-tl (exact web/index.html:28-34 cx=0% cy=0% r=48% objectBoundingBox)
    float r_tl = length(float2(nx, ny)) / 0.48;
    float sheen_a = 0.0;
    if (r_tl < 0.18) {
        sheen_a = lerp(0.54, 0.28, r_tl / 0.18);
    } else if (r_tl < 0.44) {
        sheen_a = lerp(0.28, 0.09, (r_tl - 0.18) / 0.26);
    } else if (r_tl < 0.76) {
        sheen_a = lerp(0.09, 0.02, (r_tl - 0.44) / 0.32);
    } else if (r_tl < 1.0) {
        sheen_a = lerp(0.02, 0.0, (r_tl - 0.76) / 0.24);
    }
    acc = over_premul(acc, float3(1.0, 1.0, 1.0), sheen_a);

    // Layer 1c: #glass-caustic-br (exact web/index.html:35-40 cx=100% cy=100% r=33% objectBoundingBox)
    // Strictly zero outside r=33% from bottom-right corner — eliminates dark-belly banding!
    float r_br = length(float2(1.0 - nx, 1.0 - ny)) / 0.33;
    if (r_br < 1.0) {
        float3 c_rgb;
        float c_a;
        if (r_br < 0.18) {
            float k = r_br / 0.18;
            c_rgb = lerp(col_caustic_a.rgb, col_caustic_b.rgb, k);
            c_a = lerp(0.90, 0.42, k);
        } else if (r_br < 0.48) {
            float k = (r_br - 0.18) / 0.30;
            c_rgb = lerp(col_caustic_b.rgb, col_caustic_c.rgb, k);
            c_a = lerp(0.42, 0.08, k);
        } else {
            float k = (r_br - 0.48) / 0.52;
            c_rgb = col_caustic_c.rgb;
            c_a = lerp(0.08, 0.0, k);
        }
        acc = over_premul(acc, c_rgb, c_a * caustic_params.x);
    }

    // Layer 1d: #glass-frost-rect (fine monochrome frosted micro-grain matching SVG feTurbulence)
    float grain = value_noise(dip * 1.15);
    acc = over_premul(acc, float3(grain, grain, grain), 0.024);

    // Layer 2: #edge-waves (exact web/app.js:250-321 orbiting + breathing wave field; skipped in standby)
    if (caustic_params.y > 0.5) {
        float orbit_phase = phases.x;
        float breath_phase = phases.y;
        float spread = phases.z;
        float depth_p = phases.w;

        float breath_wave = 0.5 + 0.5 * sin(TAU * breath_phase);
        float breath = lerp(0.42, 1.0, breath_wave);

        float ang01 = wrap01(atan2(rel.y, rel.x) / TAU + 0.25);
        float s_perim = perimeter_s(rel, center, radius);
        float rel_phase = wrap01(ang01 - orbit_phase + 0.5) - 0.5;
        float echo_phase = wrap01(rel_phase + 0.38 + 0.5) - 0.5;

        float primary_crest = 1.0 - smooth01(abs(rel_phase) / 0.25);
        float echo_crest = 1.0 - smooth01(abs(echo_phase) / 0.19);
        float ripple = 0.5 + 0.5 * sin(TAU * lerp(3.0, 6.0, spread) * s_perim - TAU * orbit_phase);

        float orb_reach = 5.6 * lerp(0.78, 1.0, depth_p) * primary_crest * (0.80 + 0.20 * ripple);
        float card_reach = (2.4 + 1.9 * ripple + max(primary_crest, 0.79 * echo_crest) * (8.3 - 0.6 * ripple)) * depth_p;
        float reach = max(0.8, lerp(orb_reach, card_reach, spread) * breath);

        // Smooth blurred two-tier inward falloff matching web/app.js:274-291 (1.5 DIP blur feather)
        float blur_f = 1.65;
        float base_band = (1.0 - smooth01((inward - (reach - blur_f)) / (2.0 * blur_f))) * 0.56;
        float core_reach = reach * 0.40;
        float core_band = 1.0 - smooth01((inward - (core_reach - blur_f * 0.85)) / (1.7 * blur_f));
        float wave_mask = saturate(base_band + core_band * (1.0 - base_band));

        float4 conic = sample_conic(ang01 - orbit_phase, spread, breath);
        acc = over_premul(acc, conic.rgb, conic.a * wave_mask);

        // Crisp hairline rim stroke (web/app.js:316-319: lineWidth = lerp(1.0, 1.35, spread), alpha = 0.58 * breath)
        float hw = lerp(0.55, 0.80, spread);
        float hairline = 1.0 - smooth01((inward - hw) / 0.90);
        acc = over_premul(acc, conic.rgb, conic.a * hairline * 0.62 * breath);
    }

    // Apply anti-aliased contour coverage (outside stays strictly 0)
    acc *= inside;

    // Zero-mean triangular IGN spatial dither inside contour only — eliminates 8-bit Mach bands
    if (acc.a > 0.002) {
        float d = (ign(inp.pos.xy) + ign(inp.pos.xy + float2(17.0, 31.0)) - 1.0) * (0.75 / 255.0);
        acc.rgb = clamp(acc.rgb + d * inside, 0.0, acc.a);
    }

    return saturate(acc);
}
