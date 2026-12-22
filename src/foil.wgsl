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
    @location(3) @interpolate(flat) phase: f32,
}

@vertex fn strip(@builtin(vertex_index) i: u32, @builtin(instance_index) kind: u32,
                 @location(0) rect: vec4f, @location(1) scale: f32, @location(2) phase: f32) -> Strip {
    return Strip(corner(i), rect, scale, kind, phase);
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

// Diffuse corners and a single pixel of light along each edge.
// The sweep only adds light. Selection is complete on the first frame.
fn row(p: vec2f, size: vec2f, pixel: f32, phase: f32) -> vec3f {
    let uv = p / size;
    let cool = length((p + vec2f(0, 0.1 * size.y)) / vec2f(99, 35));
    let warm = length((size - p + vec2f(0, 0.15 * size.y)) / vec2f(108, 32));
    let base = mix(rgb(0x2d3054), rgb(0x242740), saturate(uv.x * 2.0));
    var color = mix(base, rgb(0x28233e), saturate(uv.x * 2.0 - 1.0));
    let a = mix(rgb(0x7166b8), rgb(0x453e7c), saturate(cool / 0.31));
    let b = mix(rgb(0x844f88), rgb(0x563768), saturate(warm / 0.27));
    color = mix(color, a, 1.0 - smoothstep(0.25, 1.0, cool));
    color = mix(color, b, 1.0 - smoothstep(0.21, 1.0, warm));

    let top = mix(rgb(0x9ce4f9), rgb(0x9894ff), smoothstep(0.0, 0.08, uv.x));
    let bottom = mix(rgb(0xffc3ac), rgb(0xdd94db), smoothstep(0.0, 0.06, 1.0 - uv.x));
    let rim = select(bottom, top, uv.y < 0.5);
    let reach = select(1.0 - uv.x, uv.x, uv.y < 0.5);
    let edge = saturate(1.5 - min(p.y, size.y - p.y) / pixel);
    color = mix(color, rim, edge * exp(-reach * 6.3));

    if phase < 1.0 {
        let t = 1.0 - (1.0 - phase) * (1.0 - phase);
        let x = uv.x + 0.35 * (p.y - size.y * 0.5) / size.x;
        let delta = x - mix(-0.2, 1.03, t);
        let light = mix(rgb(0x75b9ff), rgb(0xe5a7ff), smoothstep(-0.25, 0.25, delta));
        color = mix(color, light, 0.16 * sin(phase * 3.141593) * exp(-delta * delta * 21.0));
    }
    return color;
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
    let color = row(p, size, pixel, in.phase);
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
