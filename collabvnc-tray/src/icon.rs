//! The icon, drawn here rather than shipped as images: CollabVNC's two linked
//! rings (the logo's ∞), with the sharing state.
//!
//! macOS: a template image (black and alpha; the menu bar colours it): solid
//! rings with a dot in each while sharing, faint rings while not, plain solid
//! rings while starting or stopped by a problem.
//! Windows: the logo's black rounded square with white rings, and a coloured
//! dot in the corner: green sharing, amber starting or stopped by a problem,
//! none while off.

/// What the icon shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Sharing,
    Off,
    Attention,
}

/// An RGBA image, `w` × `h`.
pub struct Image {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// Paint `color` (straight RGBA) over the image wherever `inside` holds,
/// anti-aliased by 4×4 supersampling.
fn paint(img: &mut Image, color: [u8; 4], inside: impl Fn(f32, f32) -> bool) {
    const N: usize = 4;
    for y in 0..img.h {
        for x in 0..img.w {
            let mut hits = 0;
            for sy in 0..N {
                for sx in 0..N {
                    let px = x as f32 + (sx as f32 + 0.5) / N as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / N as f32;
                    if inside(px, py) {
                        hits += 1;
                    }
                }
            }
            if hits == 0 {
                continue;
            }
            let a = color[3] as f32 / 255.0 * hits as f32 / (N * N) as f32;
            let i = ((y * img.w + x) * 4) as usize;
            let dst = &mut img.rgba[i..i + 4];
            let da = dst[3] as f32 / 255.0;
            let out_a = a + da * (1.0 - a);
            for c in 0..3 {
                let v = (color[c] as f32 * a + dst[c] as f32 * da * (1.0 - a)) / out_a.max(1e-6);
                dst[c] = v.round() as u8;
            }
            dst[3] = (out_a * 255.0).round() as u8;
        }
    }
}

fn ring(cx: f32, cy: f32, r: f32, width: f32) -> impl Fn(f32, f32) -> bool {
    move |x, y| {
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
        (d - r).abs() <= width / 2.0
    }
}

fn disc(cx: f32, cy: f32, r: f32) -> impl Fn(f32, f32) -> bool {
    move |x, y| (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

fn rounded(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> impl Fn(f32, f32) -> bool {
    move |x, y| {
        let qx = (x0 + r - x).max(x - (x1 - r)).max(0.0);
        let qy = (y0 + r - y).max(y - (y1 - r)).max(0.0);
        x >= x0 && x <= x1 && y >= y0 && y <= y1 && qx * qx + qy * qy <= r * r
    }
}

/// The macOS menu bar's template image: 40 × 28 px at 2 px per point, so
/// 20 × 14 pt, about the size of the system's own menu bar icons.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn menu_bar(look: Look) -> Image {
    let (w, h) = (40, 28);
    let mut img = Image { rgba: vec![0; (w * h * 4) as usize], w, h };
    let alpha = if look == Look::Off { 120 } else { 255 };
    let black = [0, 0, 0, alpha];
    let (cy, r, stroke) = (14.0, 8.0, 2.8);
    paint(&mut img, black, ring(12.0, cy, r, stroke));
    paint(&mut img, black, ring(28.0, cy, r, stroke));
    // Attention: solid rings without the dots (the menu says what's wrong).
    if look == Look::Sharing {
        paint(&mut img, black, disc(12.0, cy, 3.0));
        paint(&mut img, black, disc(28.0, cy, 3.0));
    }
    img
}

/// The Windows notification-area icon: 32 × 32 px.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn notification_area(look: Look) -> Image {
    let (w, h) = (32, 32);
    let mut img = Image { rgba: vec![0; (w * h * 4) as usize], w, h };
    paint(&mut img, [18, 18, 20, 255], rounded(1.0, 1.0, 31.0, 31.0, 7.0));
    let white = [255, 255, 255, if look == Look::Off { 150 } else { 255 }];
    paint(&mut img, white, ring(11.0, 15.0, 6.2, 2.3));
    paint(&mut img, white, ring(21.0, 15.0, 6.2, 2.3));
    let dot = match look {
        Look::Sharing => Some([34, 197, 94, 255]),
        Look::Attention => Some([245, 158, 11, 255]),
        Look::Off => None,
    };
    if let Some(color) = dot {
        paint(&mut img, [255, 255, 255, 255], disc(25.0, 25.0, 6.4));
        paint(&mut img, color, disc(25.0, 25.0, 4.9));
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ICON_DUMP=<folder> cargo test -p collabvnc-tray` writes every icon
    /// there as raw RGBA (`<name>-<w>x<h>.rgba`), to look at them.
    #[test]
    fn draws_every_look() {
        for look in [Look::Sharing, Look::Off, Look::Attention] {
            for (kind, img) in [("menubar", menu_bar(look)), ("tray", notification_area(look))] {
                assert_eq!(img.rgba.len(), (img.w * img.h * 4) as usize);
                assert!(img.rgba.chunks(4).any(|p| p[3] > 0), "{kind} {look:?} is empty");
                if let Some(dir) = std::env::var_os("ICON_DUMP") {
                    let name = format!("{kind}-{look:?}-{}x{}.rgba", img.w, img.h).to_lowercase();
                    std::fs::write(std::path::Path::new(&dir).join(name), &img.rgba).unwrap();
                }
            }
        }
    }
}
