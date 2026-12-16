//! Display geometry from CoreGraphics.
//!
//! This replaces the Windows-only `EnumDisplayDevicesW` path. It is
//! synchronous, and it reports positions in the global display space that
//! `CGEvent` also uses — top-left origin at the main display, points, other
//! displays possibly at negative coordinates — so a capture origin taken from
//! here is exactly what input injection needs to add.
//!
//! Geometry is in points, which is what input injection and the desktop map
//! work in. Capture is in pixels: each display also reports its backing scale
//! (2 on Retina), and the framebuffer is the captured region at the largest
//! scale among its displays (`Plan`), so a Retina screen is served at full
//! resolution instead of being downsampled to its point size, up to about 4K
//! (`MAX_PIXELS`); past that, ScreenCaptureKit scales it down on the GPU.
//! Input divides by that scale to get back to points.

use anyhow::{bail, Result};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGError,
    CGGetActiveDisplayList, CGMainDisplayID,
};
use tracing::info;

/// Sentinel `monitor` value meaning "capture the entire virtual desktop".
/// Same value as the Windows path, which the clients also use.
pub const UNIFIED: usize = 0xffff;

/// One active display, in global points, with its pixels per point.
#[derive(Clone, Copy, Debug)]
pub struct Disp {
    pub id: CGDirectDisplayID,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    /// Backing scale: 2.0 on Retina, 1.0 on a standard display. For a scaled
    /// Retina mode ("looks like 1800×1169") it's the mode's pixel width over
    /// its point width, which is the resolution macOS actually renders at.
    pub scale: f64,
}

impl Disp {
    /// The size to capture this display at, at `scale` pixels per point:
    /// rounded down to even, because H.264's 4:2:0 chroma needs even dimensions
    /// (a MacBook's 1117-point height is not).
    pub fn capture_size(&self, scale: f64) -> (u32, u32) {
        (px(self.w, scale) & !1, px(self.h, scale) & !1)
    }
}

/// Points → whole pixels at `scale`.
fn px(points: u32, scale: f64) -> u32 {
    ((points as f64 * scale).round() as u32).max(1)
}

/// How a set of displays maps onto one framebuffer.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    /// The region's top-left corner on the desktop, in points.
    pub x: i32,
    pub y: i32,
    /// The region's size on the desktop, in points.
    pub w: u32,
    pub h: u32,
    /// Framebuffer pixels per point: the sharpest display's backing scale, so
    /// none of them is downsampled (a standard display beside a Retina one is
    /// scaled up to match), unless that makes the frame bigger than
    /// [`MAX_PIXELS`] or [`MAX_SIDE`]; then the largest scale that fits.
    /// `COLLABVNC_SCALE` overrides it, e.g. 1 for point size to save
    /// bandwidth, or 2 to keep a large Retina setup at full resolution.
    pub scale: f64,
    /// The scale the displays would have needed for full detail, when it was
    /// lowered to fit; for the log.
    pub capped_from: Option<f64>,
    /// The framebuffer size in pixels, even in both dimensions.
    pub fb_w: u32,
    pub fb_h: u32,
}

/// The most pixels the framebuffer gets without `COLLABVNC_SCALE`: 4K UHD.
/// Hardware H.264 tops out about here, on both ends: VideoToolbox's encoder
/// fails above roughly 4096×2304, and so do many PCs' decoders (level 5.1/5.2
/// allows 8.9 million pixels a frame). A 5K display, or a Retina laptop beside
/// an external screen, would be past it at full resolution. It also keeps the
/// pixels to diff and the bits to send to roughly what a 4K Windows host has.
pub const MAX_PIXELS: f64 = 3840.0 * 2160.0;
/// The longest side the framebuffer gets without `COLLABVNC_SCALE`, for wide
/// or tall display arrangements. 4096 is the common hardware-decoder limit.
pub const MAX_SIDE: f64 = 4096.0;

impl Plan {
    pub fn of(ds: &[Disp]) -> Self {
        let forced = std::env::var("COLLABVNC_SCALE")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s > 0.0);
        Self::with(ds, forced)
    }

    fn with(ds: &[Disp], forced: Option<f64>) -> Self {
        let (x, y, w, h) = bounds(ds);
        let native = ds.iter().map(|d| d.scale).fold(1.0, f64::max);
        let (scale, capped_from) = match forced {
            Some(s) => (s, None),
            None => {
                let (wf, hf) = (w as f64, h as f64);
                let fit = (MAX_PIXELS / (wf * hf)).sqrt().min(MAX_SIDE / wf).min(MAX_SIDE / hf);
                if native > fit {
                    // Rounded down to a hundredth so the log reads cleanly
                    // and the frame stays inside the limit.
                    ((fit * 100.0).floor() / 100.0, Some(native))
                } else {
                    (native, None)
                }
            }
        };
        Self { x, y, w, h, scale, capped_from, fb_w: px(w, scale) & !1, fb_h: px(h, scale) & !1 }
    }

    /// Where display `d` lands in the framebuffer, in pixels.
    pub fn offset(&self, d: &Disp) -> (usize, usize) {
        (
            ((d.x - self.x) as f64 * self.scale).round() as usize,
            ((d.y - self.y) as f64 * self.scale).round() as usize,
        )
    }
}

/// Pixels per point of the display's current mode; 1.0 if it can't be read.
fn backing_scale(id: CGDirectDisplayID, points_wide: f64) -> f64 {
    let pixels = CGDisplayCopyDisplayMode(id)
        .map(|mode| CGDisplayMode::pixel_width(Some(&mode)))
        .unwrap_or(0);
    if pixels == 0 || points_wide < 1.0 {
        return 1.0;
    }
    // Retina modes are exact multiples; anything below 1 would be a bogus read.
    (pixels as f64 / points_wide).max(1.0)
}

/// Every active display, main display first.
pub fn displays() -> Vec<Disp> {
    let mut ids = [0 as CGDirectDisplayID; 32];
    let mut n = 0u32;
    // SAFETY: both out-pointers are valid for the lengths given.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if err != CGError::Success {
        return Vec::new();
    }
    let mut out: Vec<Disp> = ids[..n as usize]
        .iter()
        .map(|&id| {
            let r = CGDisplayBounds(id);
            Disp {
                id,
                x: r.origin.x.round() as i32,
                y: r.origin.y.round() as i32,
                w: r.size.width.round().max(1.0) as u32,
                h: r.size.height.round().max(1.0) as u32,
                scale: backing_scale(id, r.size.width),
            }
        })
        .collect();
    // CGGetActiveDisplayList already lists the main display first; make the
    // index-0-is-primary guarantee explicit rather than rely on that.
    let main = CGMainDisplayID();
    if let Some(i) = out.iter().position(|d| d.id == main) {
        out.swap(0, i);
    }
    out
}

/// Bounding box of `ds` in global points: (min x, min y, width, height).
fn bounds(ds: &[Disp]) -> (i32, i32, u32, u32) {
    let minx = ds.iter().map(|d| d.x).min().unwrap_or(0);
    let miny = ds.iter().map(|d| d.y).min().unwrap_or(0);
    let maxx = ds.iter().map(|d| d.x + d.w as i32).max().unwrap_or(1);
    let maxy = ds.iter().map(|d| d.y + d.h as i32).max().unwrap_or(1);
    (minx, miny, (maxx - minx).max(2) as u32, (maxy - miny).max(2) as u32)
}

/// The displays capture target `monitor` covers: one display, or all of them
/// for `UNIFIED`. Empty when there are no displays.
pub fn chosen(all: Vec<Disp>, monitor: usize) -> Vec<Disp> {
    if monitor == UNIFIED || all.is_empty() {
        all
    } else {
        vec![all[monitor.min(all.len() - 1)]]
    }
}

/// Initial framebuffer size for the selected target, so the `Surface` can be
/// sized before any client connects. Also logs the displays.
pub fn primary_dims(monitor: usize) -> Result<(u16, u16)> {
    let ds = displays();
    if ds.is_empty() {
        bail!("no displays found");
    }
    let target = if monitor == UNIFIED { None } else { Some(monitor.min(ds.len() - 1)) };
    for (i, d) in ds.iter().enumerate() {
        info!(
            "display {}: {}x{} pt @{}x at {},{}{}",
            i,
            d.w,
            d.h,
            d.scale,
            d.x,
            d.y,
            if target == Some(i) || target.is_none() { "  (capturing)" } else { "" }
        );
    }
    let plan = Plan::of(&chosen(ds, monitor));
    Ok((plan.fb_w.min(u16::MAX as u32) as u16, plan.fb_h.min(u16::MAX as u32) as u16))
}

/// Number of active displays (for the clients' display selector).
pub fn display_count() -> usize {
    displays().len().max(1)
}

/// Every display's rectangle on the virtual desktop, for the desktop map.
pub fn layout() -> Vec<(i32, i32, u16, u16)> {
    displays()
        .into_iter()
        .map(|d| (d.x, d.y, d.w.min(u16::MAX as u32) as u16, d.h.min(u16::MAX as u32) as u16))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp(x: i32, y: i32, w: u32, h: u32, scale: f64) -> Disp {
        Disp { id: 0, x, y, w, h, scale }
    }

    #[test]
    fn a_retina_laptop_keeps_full_resolution() {
        let p = Plan::with(&[disp(0, 0, 1512, 982, 2.0)], None);
        assert_eq!((p.scale, p.fb_w, p.fb_h, p.capped_from), (2.0, 3024, 1964, None));
    }

    #[test]
    fn a_5k_display_is_scaled_to_4k() {
        let p = Plan::with(&[disp(0, 0, 2560, 1440, 2.0)], None);
        assert_eq!((p.scale, p.fb_w, p.fb_h, p.capped_from), (1.5, 3840, 2160, Some(2.0)));
    }

    #[test]
    fn a_wide_arrangement_fits_the_longest_side() {
        // A Retina laptop beside a standard 1440p screen: 4072 points wide.
        let p = Plan::with(&[disp(0, 0, 1512, 982, 2.0), disp(1512, 0, 2560, 1440, 1.0)], None);
        assert!(p.fb_w as f64 <= MAX_SIDE && p.fb_h as f64 <= MAX_SIDE, "{p:?}");
        assert!(p.fb_w as f64 * p.fb_h as f64 <= MAX_PIXELS, "{p:?}");
        assert_eq!(p.capped_from, Some(2.0));
    }

    #[test]
    fn collabvnc_scale_wins() {
        let p = Plan::with(&[disp(0, 0, 2560, 1440, 2.0)], Some(2.0));
        assert_eq!((p.scale, p.fb_w, p.fb_h, p.capped_from), (2.0, 5120, 2880, None));
    }
}
