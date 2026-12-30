//! The app / tray icon, drawn in code: a screen with a pointer coming out of it, white on blue.
//! `app-icon` (src/bin/app_icon.rs) writes it as every platform's icon file.
//!
//! The drawing is on a grid of 1024: signed distances to its shapes, negative inside.

type P = (f32, f32);

fn round_rect((x, y): P, (x0, y0): P, (x1, y1): P, r: f32) -> f32 {
    let qx = (x - (x0 + x1) / 2.0).abs() - (x1 - x0) / 2.0 + r;
    let qy = (y - (y0 + y1) / 2.0).abs() - (y1 - y0) / 2.0 + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn polygon((x, y): P, points: &[P]) -> f32 {
    let (mut d, mut inside) = (f32::MAX, false);
    for (i, &(ax, ay)) in points.iter().enumerate() {
        let (bx, by) = points[(i + 1) % points.len()];
        let (ex, ey, wx, wy) = (bx - ax, by - ay, x - ax, y - ay);
        let t = ((wx * ex + wy * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        d = d.min((wx - ex * t).hypot(wy - ey * t));
        if (ay > y) != (by > y) && x < ax + (y - ay) / ey * ex {
            inside = !inside;
        }
    }
    if inside { -d } else { d }
}

/// How much of the pixel at `p` the screen and the pointer cover. `px`: a pixel's width on the
/// grid. `filled`: the screen is not only an outline.
fn glyph(p: P, px: f32, filled: bool) -> f32 {
    let cover = |d: f32| (0.5 - d / px).clamp(0.0, 1.0);
    let edge = round_rect(p, (202.0, 252.0), (782.0, 682.0), 86.0);
    let screen = if filled { edge - 32.0 } else { edge.abs() - 32.0 };
    let pointer = polygon(p, &[(500.0, 470.0), (622.5, 813.0), (678.5, 648.5), (843.0, 592.5)]);
    // Rounded, with a gap around it.
    (cover(screen) * (1.0 - cover(pointer - 87.0))).max(cover(pointer - 24.0))
}

/// RGBA pixels, `size`×`size`. `badge`: a green dot in the corner (being controlled).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn rgba(size: u32, badge: bool) -> Vec<u8> {
    let px = 1024.0 / size as f32;
    let cover = |d: f32| (0.5 - d / px).clamp(0.0, 1.0);
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let p = ((x as f32 + 0.5) * px, (y as f32 + 0.5) * px);
            let down = (p.0 + p.1) / 2048.0;
            let mut c = mix([37.0, 99.0, 255.0], [18.0, 189.0, 240.0], down);
            let mut a = cover(round_rect(p, (0.0, 0.0), (1024.0, 1024.0), 225.0));
            c = mix(c, [255.0; 3], glyph(p, px, false));
            if badge {
                let d = (p.0 - 819.0).hypot(p.1 - 205.0);
                c = mix(c, [255.0; 3], cover(d - 205.0));
                c = mix(c, [52.0, 199.0, 89.0], cover(d - 150.0));
                a = a.max(cover(d - 205.0));
            }
            out.extend(c.map(|v| v.round() as u8));
            out.push((a * 255.0).round() as u8);
        }
    }
    out
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t)
}

/// macOS menu bar icon: the same in black on transparent (the system tints template images);
/// while being controlled the screen is filled in.
#[cfg(target_os = "macos")]
pub fn template_rgba(size: u32, filled: bool) -> Vec<u8> {
    // Without the square around it, it takes the whole room.
    let px = 760.0 / size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for (i, o) in out.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as u32 % size, i as u32 / size);
        let p = (518.5 - 380.0 + (x as f32 + 0.5) * px, 528.5 - 380.0 + (y as f32 + 0.5) * px);
        o[3] = (glyph(p, px, filled) * 255.0).round() as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_drawing_is_where_it_should_be() {
        let px = super::rgba(64, false);
        let at = |x: usize, y: usize| &px[(y * 64 + x) * 4..][..4];
        assert_eq!(at(0, 0)[3], 0, "round corners");
        assert_eq!(at(12, 30), [255; 4], "the screen's edge");
        assert_eq!(at(38, 38), [255; 4], "the pointer");
        assert!(at(24, 24)[0] < 60 && at(24, 24)[3] == 255, "the screen's inside");
        assert_eq!(&super::rgba(64, true)[(13 * 64 + 51) * 4..][..4], [52, 199, 89, 255], "the badge");
    }
}
