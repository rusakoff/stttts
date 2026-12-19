// Two staggered rectangular lattices give the centers of the hexagonal cells.
fn hex_center(p: vec2<f32>) -> vec2<f32> {
    let period = vec2<f32>(1.7320508, 3.0);
    let first = round(p / period) * period;
    let second = (round(p / period - 0.5) + 0.5) * period;
    return select(first, second, distance(p, second) < distance(p, first));
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let cell_radius = 6.3;
    let position = in.uv * u_rune.size / cell_radius;
    let center = hex_center(position);
    let local = abs(position - center);
    let edge = max(local.x, dot(local, vec2<f32>(0.5, 0.8660254)));
    let cell = 1.0 - smoothstep(0.745, 0.845, edge);
    let uv = center * cell_radius / max(u_rune.size, vec2<f32>(1.0));

    let base = rune_from_srgb(vec4<f32>(rune_linear_to_srgb(u_rune.params[0].rgb), 1.0)).rgb;
    let blue = u_rune.params[1].rgb;
    let accent = u_rune.params[2].rgb;
    let brightness = u_rune.params[3].x;
    let pulse = u_rune.params[3].y;
    let t = u_rune.time * u_rune.params[3].z;
    let voice = u_rune.params[4].x;
    let x = uv.x;
    let crest = 0.68 + (0.12 + 0.09 * voice) * sin(7.8 * x - t)
        + 0.06 * cos(13.0 * x + 0.65 * t);
    let band = (uv.y - crest) / (0.045 + 0.043 * voice);
    let line = exp(-0.5 * band * band);
    let glow = exp(-0.085 * band * band);
    let echo = (uv.y - crest - 0.145) / 0.045;
    let second_line = 0.15 * exp(-0.5 * echo * echo);
    let sides = smoothstep(0.0, 0.23, x) * (1.0 - smoothstep(0.76, 1.0, x));
    let lower = smoothstep(0.14, 0.68, uv.y) * (1.0 - smoothstep(0.89, 1.0, uv.y));
    let strength = brightness * (1.0 - pulse * (0.5 - 0.5 * cos(3.2 * t))) + 0.54 * voice;
    let density = cell * sides * lower;
    let color = mix(blue, accent, smoothstep(0.17, 0.77, x + 0.07 * sin(t)));
    let halo = density * color * (0.045 + strength * 0.43 * glow);
    let highlight = density * strength * (line + second_line) * mix(color, vec3<f32>(1.0), 0.38);
    return vec4<f32>(base + halo + highlight, 1.0);
}
