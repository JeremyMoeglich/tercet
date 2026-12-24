@vertex fn cover(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let v = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    return vec4f(v[i], 0, 1);
}

@fragment fn zero() -> @location(0) vec4f { return vec4f(0); }

struct Placement {
    // The corner of the image, in pixels of the target.
    origin: vec2f,
    // Texels under each pixel.
    scale: vec2f,
    // The least number of texels to average.
    least: f32,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var linear: sampler;
@group(0) @binding(2) var<uniform> place: Placement;

// Two neighboring texels, weighted by how much of each lies in the span.
// The sampler blends them in one read. Returns its position and weight.
fn pair(span: vec2f, i: f32) -> vec2f {
    let covered = max(min(vec2f(span.y), vec2f(i + 1, i + 2)) - max(vec2f(span.x), vec2f(i, i + 1)), vec2f(0));
    let weight = covered.x + covered.y;
    return vec2f(i + 0.5 + covered.y / max(weight, 1e-9), weight);
}

// Rectangle quadrature. A pixel covers a rectangle of the image and shows the
// exact average of the light in it. This is sharp and free of aliasing at any
// scale, and shows the image as it is at 1:1 apart from sRGB rounding. The
// texture holds light multiplied by alpha. The sampler decodes sRGB before it
// blends.
@fragment fn area(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let size = vec2f(textureDimensions(image));
    let mid = (pos.xy - place.origin) * place.scale;
    let half = 0.5 * max(place.scale, vec2f(place.least));
    let lo = clamp(mid - half, vec2f(0), size);
    let hi = clamp(mid + half, vec2f(0), size);
    var sum = vec4f(0);
    var total = 0.0;
    for (var y = floor(lo.y); y < hi.y; y += 2) {
        let row = pair(vec2f(lo.y, hi.y), y);
        for (var x = floor(lo.x); x < hi.x; x += 2) {
            let column = pair(vec2f(lo.x, hi.x), x);
            let weight = row.y * column.y;
            sum += weight * textureSampleLevel(image, linear, vec2f(column.x, row.x) / size, 0);
            total += weight;
        }
    }
    let color = sum / max(total, 1e-9);
    let light = color.rgb / max(color.a, 1e-6);
    let srgb = select(1.055 * pow(light, vec3f(1 / 2.4)) - 0.055, 12.92 * light, light <= vec3f(0.0031308));
    return vec4f(srgb * color.a, color.a);
}
