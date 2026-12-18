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

// A fan of three tapered lines. Keeping the geometry in points makes the
// etching independent of the width of the tree and the picker.
fn streaks(corner: vec2f, reach: f32, pixel: f32) -> f32 {
    let t = saturate(1.0 - corner.y / reach);
    let bend = t * t * vec3f(6.0, 8.5, 11.0);
    let centers = vec3f(-5.4, -2.8, -0.25) + t * (6.0 + bend);
    let slope = (6.0 + 3.0 * bend) / reach;
    let dist = abs(corner.x - centers) * inverseSqrt(1.0 + slope * slope);
    let radius = vec3f(0.5, 0.78, 0.46) * smoothstep(0.0, 0.48, t);
    let lines = clamp(0.5 + (radius - dist) / pixel, vec3f(0.0), vec3f(1.0));
    return dot(lines, vec3f(0.7, 1.0, 0.56)) * smoothstep(0.0, 0.28, t);
}

fn row(p: vec2f, size: vec2f, pixel: f32, picker: bool) -> vec3f {
    let uv = p / size;
    let d = min(p, size - p);
    let sweep = smoothstep(0.0, 1.0, uv.x);
    let dark = mix(rgb(0x263254), rgb(0x30213f), sweep);
    let glass = mix(dark, rgb(0x21233a), 0.76 * (1.0 - exp(-d.x / 72.0)));

    // Cool light on the upper left rim, warm on the lower right.
    let a = exp(-p.x / 42.0) * (1.0 - uv.y);
    let b = exp((p.x - size.x) / 42.0) * uv.y;
    let hue = spectrum(mix(0.25, 0.72, sweep) + 0.25 * (b - a));
    let edge = 1.0 - smoothstep(1.0 - pixel * 0.5, 1.0 + pixel * 0.5, d.y);
    let rim = edge * (0.06 + 0.64 * (a + b));
    let band = 0.18 * exp(-d.x / 10.0) + 0.12 * (a + b) * exp(-d.y / 5.0);
    let base = mix(glass, hue, band + rim);

    // Keep the accents inside the margins of the label and status icons.
    let lead = uv.x < 0.5;
    let corner = select(size - p, p, lead);
    let shine = streaks(corner, select(27.0, 21.0, picker), pixel);
    return mix(base, rgb(0xfafcff), shine * select(0.62, 1.0, lead));
}

fn ink(in: Strip) -> vec4f {
    // All distances are in UI points, independent of the clip and window DPI.
    let pixel = 1.0 / in.scale;
    let p = in.pos.xy * pixel - in.rect.xy;
    let size = in.rect.zw;
    let uv = p / size;
    let d = min(p, size - p);
    if in.kind == 2u || in.kind == 3u {
        let y = size.y - p.y;
        let edge = 1.0 - smoothstep(2.0 - 0.5 * pixel, 2.0 + 0.5 * pixel, y);
        return vec4f(mix(rgb(0x9291ff), spectrum(uv.x), edge), max(edge, 0.16 * exp(-y / 11.0)));
    }
    let color = row(p, size, pixel, in.kind == 1u);
    if in.kind != 1u { return vec4f(color, 1.0); }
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
