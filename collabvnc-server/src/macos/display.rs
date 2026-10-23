//! Display geometry from CoreGraphics.
//!
//! This replaces the Windows-only `EnumDisplayDevicesW` path. It is
//! synchronous, and it reports positions in the global display space that
//! `CGEvent` also uses — top-left origin at the main display, points, other
//! displays possibly at negative coordinates — so a capture origin taken from
//! here is exactly what input injection needs to add.
//!
//! Sizes are in points, not pixels. That is deliberate: input is injected in
//! points, so a point-sized framebuffer maps 1:1 with no scale factor to carry
//! around, and it matches what the previous `scrap`/CGDisplayStream path
//! captured. On a Retina display it means ScreenCaptureKit downsamples on the
//! GPU from the native pixel resolution.

use anyhow::{bail, Result};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGError, CGGetActiveDisplayList, CGMainDisplayID,
};
use tracing::info;

/// Sentinel `monitor` value meaning "capture the entire virtual desktop".
/// Same value as the Windows path, which the clients also use.
pub const UNIFIED: usize = 0xffff;

/// One active display, in global points.
#[derive(Clone, Copy, Debug)]
pub struct Disp {
    pub id: CGDirectDisplayID,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Disp {
    /// The size to capture at: rounded down to even, because H.264's 4:2:0
    /// chroma needs even dimensions (a MacBook's 1117-point height is not).
    pub fn capture_size(&self) -> (u32, u32) {
        (self.w & !1, self.h & !1)
    }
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

/// Bounding box of `ds` in global points: (min x, min y, width, height), the
/// size rounded down to even for the encoder.
pub fn bounds(ds: &[Disp]) -> (i32, i32, u32, u32) {
    let minx = ds.iter().map(|d| d.x).min().unwrap_or(0);
    let miny = ds.iter().map(|d| d.y).min().unwrap_or(0);
    let maxx = ds.iter().map(|d| d.x + d.w as i32).max().unwrap_or(1);
    let maxy = ds.iter().map(|d| d.y + d.h as i32).max().unwrap_or(1);
    let w = ((maxx - minx).max(2) as u32) & !1;
    let h = ((maxy - miny).max(2) as u32) & !1;
    (minx, miny, w, h)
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
            "display {}: {}x{} pt at {},{}{}",
            i,
            d.w,
            d.h,
            d.x,
            d.y,
            if target == Some(i) || target.is_none() { "  (capturing)" } else { "" }
        );
    }
    let (w, h) = match target {
        Some(i) => ds[i].capture_size(),
        None => {
            let (_, _, w, h) = bounds(&ds);
            (w, h)
        }
    };
    Ok((w.min(u16::MAX as u32) as u16, h.min(u16::MAX as u32) as u16))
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
