// The same covering triangle handles image conversion and the clipped UI pieces.
fn corner(i: u32) -> vec4f {
    let v = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    return vec4f(v[i], 0, 1);
}

@vertex fn cover(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return corner(i);
}

@fragment fn zero() -> @location(0) vec4f { return vec4f(0); }

struct Strip {
    @builtin(position) pos: vec4f,
    @location(0) @interpolate(flat) rect: vec4f,
    @location(1) @interpolate(flat) scale: f32,
    @location(2) @interpolate(flat) kind: u32,
}

@vertex fn strip(@builtin(vertex_index) i: u32, @builtin(instance_index) kind: u32,
                 @location(0) rect: vec4f, @location(1) scale: f32) -> Strip {
    return Strip(corner(i), rect, scale, kind);
}

fn rgb(hex: u32) -> vec3f {
    return vec3f((vec3u(hex) >> vec3u(16, 8, 0)) & vec3u(255)) / 255.0;
}

fn spectrum(t: f32) -> vec3f {
    var c = mix(rgb(0x8ca1ff), rgb(0xa8e7ff), smoothstep(0.0, 0.21, t));
    c = mix(c, rgb(0xf6feff), smoothstep(0.14, 0.41, t));
    c = mix(c, rgb(0xfffef1), smoothstep(0.4, 0.52, t));
    c = mix(c, rgb(0xffebbc), smoothstep(0.5, 0.65, t));
    c = mix(c, rgb(0xffbdcf), smoothstep(0.59, 0.84, t));
    return mix(c, rgb(0xc5a5ff), smoothstep(0.8, 1.0, t));
}

// A faint fan of curved lines comes off either end of the selected file.
// Keep it close to the edge so it falls away behind the neighboring labels.
fn reflection(p: vec2f, size: vec2f, pixel: f32) -> vec4f {
    let left = p.x < size.x * 0.5;
    let x = min(p.x, size.x - p.x);
    let y = abs(p.y - size.y * 0.5) - size.y * 0.5;
    let t = smoothstep(0.1, 0.9, p.x / size.x);
    let c = mix(rgb(0xff80bf), rgb(0x809cff), select(t, 1.0 - t, p.y < 0.0));
    let s = 1.0 + x * 0.065;
    let band = (y + 3.0) * s / 5.0;
    let width = pixel * length(vec2f((y + 3.0) * 0.065, s)) / 5.0;
    let line = 1.0 - smoothstep(0.055, 0.055 + width, abs(fract(band) - 0.5));
    let fade = (1.0 - smoothstep(1.0, 11.0, band)) * (1.0 - smoothstep(0.2, 0.7, width));
    let a = 0.14 * exp(-y / 7.0) + 0.32 * line * fade * select(0.64, 1.0, left);
    return vec4f(c, a);
}

fn ink(in: Strip) -> vec4f {
    // All distances are in UI points, independent of the clip and window DPI.
    let pixel = 1.0 / in.scale;
    let p = in.pos.xy * pixel - in.rect.xy;
    let size = in.rect.zw;
    let uv = p / size;
    let d = min(p, size - p);
    if in.kind >= 2u {
        let y = size.y - p.y;
        let edge = 1.0 - smoothstep(2.0 - 0.5 * pixel, 2.0 + 0.5 * pixel, y);
        return vec4f(mix(rgb(0x9291ff), spectrum(uv.x), edge), max(edge, 0.16 * exp(-y / 11.0)));
    }
    let file = in.kind == 0u;
    if file && d.y < 0.0 {
        return reflection(p, size, pixel);
    }

    // Only the spectrum scales with width. The engraved lines keep their
    // pitch and inclination even while resizing a panel.
    let t = uv.x + 0.045 * (uv.y - 0.5);
    let stripe = abs(fract((p.x + 0.63 * p.y) / 4.0) - 0.5) * 4.0;
    let groove = 1.0 - smoothstep(0.6 - 0.59 * pixel, 0.6 + 0.59 * pixel, stripe);
    let ends = pow(abs(2.0 * uv.x - 1.0), 3.0);
    let shine = 0.42 * (1.0 - smoothstep(0.0, 0.18, abs(t - 0.66)));
    let etch = groove * (0.08 + 0.66 * ends + shine) * select(0.32, 1.0, file);
    let rim = 0.65 * (1.0 - smoothstep(1.0 - pixel * 0.5, 1.0 + pixel * 0.5, d.y));
    let color = mix(spectrum(t), vec3f(1.0), max(etch, rim));
    if file { return vec4f(color, 1.0); }
    let distance = length(max(vec2f(4.0) - d, vec2f(0))) - 4.0;
    return vec4f(color, clamp(0.5 - distance * in.scale, 0.0, 1.0));
}

@fragment fn foil(in: Strip) -> @location(0) vec4f {
    return ink(in);
}

@fragment fn foil_srgb(in: Strip) -> @location(0) vec4f {
    let c = ink(in);
    let linear = select(pow((c.rgb + 0.055) / 1.055, vec3f(2.4)), c.rgb / 12.92, c.rgb < vec3f(0.04045));
    return vec4f(linear, c.a);
}
