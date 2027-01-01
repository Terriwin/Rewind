//! The Rewind mark: an arrow back made of three streaks of wind. Drawn from one
//! outline for the panel, the tray, shortcuts and, through build.rs, the program file.

/// Convex polygons on a 48 px grid.
pub const SHAPE: [&[(f32, f32)]; 3] = [
    &[(23., 7.), (45., 7.), (40., 16.), (14., 16.)],
    &[(12., 19.), (35., 19.), (30., 29.), (12., 29.), (6., 24.)],
    &[(14., 32.), (42., 32.), (37., 41.), (23., 41.)],
];
fn inside(x: f32, y: f32) -> bool {
    SHAPE.iter().any(|p| {
        let n = p.len();
        (0..n).all(|i| {
            let ((ax, ay), (bx, by)) = (p[i], p[(i + 1) % n]);
            (bx - ax) * (y - ay) - (by - ay) * (x - ax) >= 0.
        })
    })
}
fn coverage(size: usize, px: usize, py: usize, margin: f32) -> f32 {
    const N: usize = 6;
    let k = 48. / (size as f32 * (1. - 2. * margin));
    let at =
        |p: usize, i: usize| (p as f32 + (i as f32 + 0.5) / N as f32 - size as f32 * margin) * k;
    let hits = (0..N * N)
        .filter(|i| inside(at(px, i % N), at(py, i / N)))
        .count();
    hits as f32 / (N * N) as f32
}
/// Straight RGBA. A tile has the colour behind a dark mark, otherwise only the mark is drawn.
pub fn pixels(size: usize, color: [u8; 3], tile: bool) -> Vec<u8> {
    let bright = color.iter().map(|v| u32::from(*v)).sum::<u32>() > 300;
    let mark: [u8; 3] = if bright { [7, 19, 28] } else { [255; 3] };
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let a = coverage(size, x, y, if tile { 0.13 } else { 0. });
            if tile {
                let mix = |i: usize| {
                    (f32::from(color[i]) * (1. - a) + f32::from(mark[i]) * a).round() as u8
                };
                out.extend([mix(0), mix(1), mix(2), 255]);
            } else {
                out.extend([color[0], color[1], color[2], (a * 255.).round() as u8]);
            }
        }
    }
    out
}
/// A white dot with a clear edge in the lower right corner.
#[allow(dead_code)] // Not needed by the build script.
pub fn badge(rgba: &mut [u8], size: usize) {
    let r = size as f32 * 0.25;
    let center = size as f32 - r;
    for (i, p) in rgba.chunks_mut(4).enumerate() {
        let (x, y) = ((i % size) as f32 + 0.5, (i / size) as f32 + 0.5);
        let d = ((x - center).powi(2) + (y - center).powi(2)).sqrt();
        if d < r + 1.5 {
            let a = (r - d + 0.5).clamp(0., 1.);
            p.copy_from_slice(&[255, 255, 255, (a * 255.) as u8]);
        }
    }
}
pub const SIZES: [usize; 7] = [16, 20, 24, 32, 48, 64, 256];
/// One image as stored in icon files and resources: header, BGRA rows upwards, empty mask.
pub fn image(size: usize, color: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(40u32.to_le_bytes());
    out.extend((size as i32).to_le_bytes());
    out.extend((size as i32 * 2).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend([0; 24]);
    let rgba = pixels(size, color, true);
    for row in rgba.chunks(size * 4).rev() {
        for p in row.chunks(4) {
            out.extend([p[2], p[1], p[0], p[3]]);
        }
    }
    out.extend(vec![0; size.div_ceil(32) * 4 * size]);
    out
}
/// Width, height, palette, reserved, planes, depth and length of one image.
pub fn entry(size: usize, bytes: usize) -> Vec<u8> {
    let side = if size >= 256 { 0 } else { size as u8 };
    let mut out = vec![side, side, 0, 0];
    out.extend(1u16.to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend((bytes as u32).to_le_bytes());
    out
}
pub fn header() -> Vec<u8> {
    [0u16, 1, SIZES.len() as u16]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}
#[allow(dead_code)] // Not needed by the build script.
pub fn ico(color: [u8; 3]) -> Vec<u8> {
    let images: Vec<_> = SIZES.iter().map(|s| image(*s, color)).collect();
    let mut out = header();
    let mut offset = 6 + 16 * images.len();
    for (size, data) in SIZES.iter().zip(&images) {
        out.extend(entry(*size, data.len()));
        out.extend((offset as u32).to_le_bytes());
        offset += data.len();
    }
    out.extend(images.concat());
    out
}
