//! Cross-platform screen capture.
//!
//! Uses `scrap`, which selects the fast native path on each OS (DXGI Desktop
//! Duplication on Windows, X11 SHM on Linux, CoreGraphics on macOS). Captured
//! BGRA frames are diffed into the shared [`Surface`] tile-by-tile, so only
//! changed regions ever reach the encoders.
//!
//! Two capture modes, selected by the `monitor` index:
//!   * a single display (`0..N`), rotated to its displayed orientation; or
//!   * the entire virtual desktop (`monitor == UNIFIED`), compositing every
//!     display into one surface at its desktop offset (with per-display
//!     rotation), so you can pan/scroll across all monitors at once.
//!
//! `scrap`'s `Capturer` is not `Send` (it owns platform handles), so capture
//! runs on a dedicated OS thread and every `Capturer` is created there.

use std::io::ErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use collabvnc_vnc::Surface;
use scrap::{Capturer, Display};
use tokio::sync::watch;
use tracing::{error, info, warn};

/// Sentinel `monitor` value meaning "capture the entire virtual desktop".
/// Real display indices are small (0..N), so this never collides.
pub const UNIFIED: usize = 0xffff;

/// Initial surface dimensions for the selected target, read up front so the
/// [`Surface`] can be sized before any client connects. Also logs the displays.
pub fn primary_dims(monitor: usize) -> Result<(u16, u16)> {
    if monitor == UNIFIED {
        if let Some((w, h)) = virtual_desktop_dims() {
            info!("entire-desktop capture: {}x{}", w, h);
            return Ok((w, h));
        }
    }
    let all = Display::all().context("cannot enumerate displays")?;
    if all.is_empty() {
        anyhow::bail!("no displays found");
    }
    let idx = monitor.min(all.len() - 1);
    for (i, d) in all.iter().enumerate() {
        info!(
            "monitor {}: {}x{}{}",
            i,
            d.width(),
            d.height(),
            if i == idx { "  (capturing)" } else { "" }
        );
    }
    Ok((all[idx].width() as u16, all[idx].height() as u16))
}

/// Number of displays available (for the web viewer's monitor selector).
pub fn display_count() -> usize {
    Display::all().map(|v| v.len()).unwrap_or(1).max(1)
}

/// Every attached display's rectangle on the virtual desktop, in desktop
/// coordinates (x/y may be negative; the primary display sits at 0,0). Empty
/// when the platform can't report geometry — clients then fall back to drawing
/// the captured framebuffer as the whole desktop.
pub fn layout() -> Vec<(i32, i32, u16, u16)> {
    all_display_geometry()
        .into_iter()
        .map(|(x, y, w, h, _orient)| (x, y, w, h))
        .collect()
}

/// One display in a unified (entire-desktop) capture: its capturer plus its
/// virtual-desktop position, logical (post-rotation) size, and orientation.
struct DispCap {
    cap: Capturer,
    px: i32,
    py: i32,
    lw: u16,
    lh: u16,
    orient: u32,
}

enum Mode {
    Single {
        cap: Capturer,
        orient: u32,
    },
    Unified {
        disps: Vec<DispCap>,
        minx: i32,
        miny: i32,
        w: usize,
        h: usize,
        comp: Vec<u8>,
    },
}

/// Build the capture set for the requested target, and publish the captured
/// region's virtual-desktop origin (+ unified flag) for input mapping.
fn build_mode(monitor: usize, mon_pos: &crate::MonitorPos) -> Result<Mode> {
    if monitor == UNIFIED {
        let mut geoms_left = all_display_geometry();
        let displays = Display::all().context("cannot enumerate displays")?;
        let mut disps: Vec<DispCap> = Vec::new();
        for d in displays {
            let cap = Capturer::new(d).context("failed to start a display capturer")?;
            let cw = cap.width() as u16;
            let ch = cap.height() as u16;
            // Match this display to a Windows geometry by its logical size.
            let gi = geoms_left.iter().position(|g| g.2 == cw && g.3 == ch);
            let (px, py, orient) = if let Some(gi) = gi {
                let g = geoms_left.remove(gi);
                (g.0, g.1, g.4)
            } else {
                (0, 0, 0)
            };
            disps.push(DispCap { cap, px, py, lw: cw, lh: ch, orient });
        }
        if disps.is_empty() {
            anyhow::bail!("no displays for unified capture");
        }
        let minx = disps.iter().map(|d| d.px).min().unwrap();
        let miny = disps.iter().map(|d| d.py).min().unwrap();
        let maxx = disps.iter().map(|d| d.px + d.lw as i32).max().unwrap();
        let maxy = disps.iter().map(|d| d.py + d.lh as i32).max().unwrap();
        let w = (maxx - minx).max(1) as usize;
        let h = (maxy - miny).max(1) as usize;
        mon_pos.x.store(minx, Ordering::Relaxed);
        mon_pos.y.store(miny, Ordering::Relaxed);
        mon_pos.w.store(w as u32, Ordering::Relaxed);
        mon_pos.h.store(h as u32, Ordering::Relaxed);
        mon_pos.unified.store(true, Ordering::Relaxed);
        info!(
            "entire-desktop capture: {} displays → {}x{} at desktop {},{}",
            disps.len(),
            w,
            h,
            minx,
            miny
        );
        Ok(Mode::Unified { disps, minx, miny, w, h, comp: vec![0u8; w * h * 4] })
    } else {
        let cap = new_capturer(monitor)?;
        let (px, py, orient) = display_geometry(cap.width() as u16, cap.height() as u16);
        // Logical (post-rotation) size: 90°/270° transpose the captured frame.
        let (lw, lh) = if orient == 1 || orient == 3 {
            (cap.height() as u32, cap.width() as u32)
        } else {
            (cap.width() as u32, cap.height() as u32)
        };
        mon_pos.x.store(px, Ordering::Relaxed);
        mon_pos.y.store(py, Ordering::Relaxed);
        mon_pos.w.store(lw, Ordering::Relaxed);
        mon_pos.h.store(lh, Ordering::Relaxed);
        mon_pos.unified.store(false, Ordering::Relaxed);
        info!(
            "capture monitor {}: {}x{} at desktop {},{} (orientation {})",
            monitor,
            cap.width(),
            cap.height(),
            px,
            py,
            orient
        );
        Ok(Mode::Single { cap, orient })
    }
}

/// How long to wait before trying to open the capture again.
const RETRY: Duration = Duration::from_secs(1);

/// Open the capture target. Entire-desktop capture can fail to start on some
/// GPUs and drivers (multi-output duplication), so that falls back to the
/// primary display, which needs a single, more widely supported duplication;
/// if that fails too, the target stays as it was for the next try.
fn open_target(cur_mon: &mut usize, monitor: &AtomicUsize, mon_pos: &crate::MonitorPos) -> Result<Mode> {
    match build_mode(*cur_mon, mon_pos) {
        Err(e) if *cur_mon == UNIFIED => {
            let m = build_mode(0, mon_pos)?;
            warn!("entire-desktop capture init failed ({e:#}); falling back to primary display");
            *cur_mon = 0;
            monitor.store(0, Ordering::Relaxed);
            Ok(m)
        }
        r => r,
    }
}

/// Spawn the capture thread. Captures either a single display or the entire
/// virtual desktop (see [`UNIFIED`]); switching `monitor` at runtime rebuilds
/// the capture set, and the surface auto-resizes. `mon_pos` tracks the captured
/// region's virtual-desktop origin so input lands on the right monitor.
pub fn spawn_capture(
    surface: Arc<Mutex<Surface>>,
    frame_tx: watch::Sender<u64>,
    fps: u32,
    monitor: Arc<AtomicUsize>,
    rotate_cw: bool,
    mon_pos: Arc<crate::MonitorPos>,
) {
    let interval = Duration::from_secs_f64(1.0 / fps.max(1) as f64);

    std::thread::spawn(move || {
        let mut rot_buf: Vec<u8> = Vec::new();
        let mut cur_mon = monitor.load(Ordering::Relaxed);
        // Option so we can DROP the current capture set (releasing its DXGI
        // duplications) BEFORE opening the new one — a display can only be
        // duplicated once at a time, so unified→single would otherwise fail.
        // None while there's nothing to capture from; the loop keeps trying.
        let mut mode: Option<Mode> = None;
        let mut last_try: Option<Instant> = None;
        let mut last_problem = String::new();

        let mut ok_frames = 0u64;
        let mut changed_frames = 0u64;
        let mut wouldblock = 0u64;
        let mut got_first = false;
        let mut cap_errors = 0u32; // consecutive capture errors before any frame
        let mut last_log = Instant::now();

        loop {
            let start = Instant::now();

            // Live target switch (e.g. from the web viewer).
            let want_mon = monitor.load(Ordering::Relaxed);
            if want_mon != cur_mon {
                mode = None; // drop current capturers first (release duplications)
                cur_mon = want_mon;
                got_first = false;
                cap_errors = 0;
                last_try = None;
            }

            // Open the target, now or again after a failure: Windows refuses
            // for a while when the computer starts, and around the lock screen
            // and UAC prompts, so a failure is never final.
            if mode.is_none() && last_try.map_or(true, |t| t.elapsed() >= RETRY) {
                last_try = Some(Instant::now());
                #[cfg(windows)]
                crate::win::service::follow_input_desktop(false);
                match open_target(&mut cur_mon, &monitor, &mon_pos) {
                    Ok(m) => {
                        mode = Some(m);
                        last_problem.clear();
                    }
                    Err(e) => {
                        let why = format!("{e:#}");
                        if why != last_problem {
                            error!("screen capture unavailable: {why}; trying again every second");
                            last_problem = why;
                        }
                    }
                }
            }

            let mut needs_rebuild = false;
            let changed = match mode.as_mut() {
                Some(Mode::Single { cap, orient }) => capture_single(
                    cap,
                    *orient,
                    rotate_cw,
                    &surface,
                    &mut rot_buf,
                    &mut ok_frames,
                    &mut wouldblock,
                    &mut got_first,
                    &mut needs_rebuild,
                ),
                Some(Mode::Unified { disps, minx, miny, w, h, comp }) => capture_unified(
                    disps,
                    *minx,
                    *miny,
                    *w,
                    *h,
                    comp,
                    rotate_cw,
                    &surface,
                    &mut rot_buf,
                    &mut ok_frames,
                    &mut wouldblock,
                    &mut got_first,
                    &mut needs_rebuild,
                ),
                None => false,
            };

            if changed {
                changed_frames += 1;
                let (seq, sw, sh) = {
                    let s = surface.lock().unwrap();
                    let (sw, sh) = s.dims();
                    (s.seq(), sw, sh)
                };
                // Publish the captured region's size alongside its origin, so
                // clients can place the framebuffer on the desktop map.
                mon_pos.w.store(sw as u32, Ordering::Relaxed);
                mon_pos.h.store(sh as u32, Ordering::Relaxed);
                let _ = frame_tx.send(seq);
            }

            if needs_rebuild {
                drop(mode.take()); // release before reopening
                std::thread::sleep(Duration::from_millis(200));
                // If entire-desktop capture keeps erroring before delivering any
                // frame, the multi-output duplication isn't working on this
                // GPU/driver — fall back to the primary display.
                if cur_mon == UNIFIED && !got_first {
                    cap_errors += 1;
                    if cap_errors >= 3 {
                        warn!("entire-desktop capture failing; falling back to primary display");
                        cur_mon = 0;
                        monitor.store(0, Ordering::Relaxed);
                        cap_errors = 0;
                    }
                }
                last_try = None;
                got_first = false;
            }

            if last_log.elapsed() >= Duration::from_secs(1) {
                if mode.is_none() {
                    // Said already, when it failed to open.
                } else if !got_first {
                    warn!(
                        "no frames captured yet ({} idle); screen static or capturer not delivering",
                        wouldblock
                    );
                } else {
                    info!(
                        "capture: {} frames/s, {} changed, {} idle",
                        ok_frames, changed_frames, wouldblock
                    );
                }
                ok_frames = 0;
                changed_frames = 0;
                wouldblock = 0;
                last_log = Instant::now();
            }

            let elapsed = start.elapsed();
            if elapsed < interval {
                std::thread::sleep(interval - elapsed);
            }
        }
    });
}

/// Capture one display into the surface (rotated to its displayed orientation).
#[allow(clippy::too_many_arguments)]
fn capture_single(
    cap: &mut Capturer,
    orient: u32,
    rotate_cw: bool,
    surface: &Arc<Mutex<Surface>>,
    rot_buf: &mut Vec<u8>,
    ok_frames: &mut u64,
    wouldblock: &mut u64,
    got_first: &mut bool,
    needs_rebuild: &mut bool,
) -> bool {
    let cap_w = cap.width();
    let cap_h = cap.height();
    match cap.frame() {
        Ok(frame) => {
            *ok_frames += 1;
            *got_first = true;
            if cap_h == 0 {
                return false;
            }
            let stride = frame.len() / cap_h;
            let (src, src_stride, w, h) =
                orient_frame(&frame[..], stride, cap_w as u16, cap_h as u16, orient, rotate_cw, rot_buf);
            let mut s = surface.lock().unwrap();
            s.update_bgra(src, src_stride, w, h)
        }
        Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
            *wouldblock += 1;
            false
        }
        Err(e) => {
            warn!("capture error ({e}); rebuilding capturer");
            *needs_rebuild = true;
            false
        }
    }
}

/// Capture every display and composite into one virtual-desktop surface.
#[allow(clippy::too_many_arguments)]
fn capture_unified(
    disps: &mut [DispCap],
    minx: i32,
    miny: i32,
    w: usize,
    h: usize,
    comp: &mut [u8],
    rotate_cw: bool,
    surface: &Arc<Mutex<Surface>>,
    rot_buf: &mut Vec<u8>,
    ok_frames: &mut u64,
    wouldblock: &mut u64,
    got_first: &mut bool,
    needs_rebuild: &mut bool,
) -> bool {
    let mut any = false;
    for d in disps.iter_mut() {
        let cw = d.cap.width();
        let ch = d.cap.height();
        match d.cap.frame() {
            Ok(frame) => {
                *ok_frames += 1;
                *got_first = true;
                any = true;
                if ch == 0 {
                    continue;
                }
                let stride = frame.len() / ch;
                let offx = (d.px - minx).max(0) as usize;
                let offy = (d.py - miny).max(0) as usize;
                let (src, src_stride, sw, sh) =
                    orient_frame(&frame[..], stride, cw as u16, ch as u16, d.orient, rotate_cw, rot_buf);
                blit(comp, w * 4, w, h, src, src_stride, sw as usize, sh as usize, offx, offy);
            }
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                *wouldblock += 1;
            }
            Err(e) => {
                // A DXGI duplication was lost (resolution/mode change, UAC/secure
                // desktop, GPU reset, etc.). Rebuild the whole capture set rather
                // than spinning on the dead capturer every frame. Break so we log
                // and rebuild once instead of flooding for every display.
                warn!("unified capture lost ({e}); rebuilding capturers");
                *needs_rebuild = true;
                break;
            }
        }
    }
    if any {
        let mut s = surface.lock().unwrap();
        s.update_bgra(comp, w * 4, w as u16, h as u16)
    } else {
        false
    }
}

/// Resolve a captured native frame into its displayed orientation. Returns a
/// slice (the original frame for 0°, or `rot` for a rotation) plus stride and
/// the logical width/height.
fn orient_frame<'a>(
    frame: &'a [u8],
    stride: usize,
    cap_w: u16,
    cap_h: u16,
    orient: u32,
    rotate_cw: bool,
    rot: &'a mut Vec<u8>,
) -> (&'a [u8], usize, u16, u16) {
    let buf_w = (stride / 4).max(1);
    let total = cap_w as usize * cap_h as usize;
    let mut turns = (orient & 3) as u8;
    if !rotate_cw && (turns == 1 || turns == 3) {
        turns = 4 - turns;
    }
    // Native source geometry: 90°/270° displays are duplicated landscape, so
    // their true dims are (row width × pixels/row width). 0°/180° already match
    // the reported size (modulo row padding, handled by buf_w).
    let (sw, sh) = if turns == 1 || turns == 3 {
        (buf_w, (total / buf_w).max(1))
    } else {
        ((cap_w as usize).min(buf_w), cap_h as usize)
    };
    if turns == 0 {
        (frame, stride, sw as u16, sh as u16)
    } else {
        let (dw, dh) = rotate_bgra_turns(frame, stride, sw, sh, turns, rot);
        (&rot[..], dw * 4, dw as u16, dh as u16)
    }
}

/// Copy a tightly/strided BGRA region into `dst` at (ox, oy), clipping to dst.
#[allow(clippy::too_many_arguments)]
fn blit(
    dst: &mut [u8],
    dst_stride: usize,
    dst_w: usize,
    dst_h: usize,
    src: &[u8],
    src_stride: usize,
    sw: usize,
    sh: usize,
    ox: usize,
    oy: usize,
) {
    if ox >= dst_w {
        return;
    }
    let copy_w = sw.min(dst_w - ox);
    if copy_w == 0 {
        return;
    }
    for y in 0..sh {
        let dy = oy + y;
        if dy >= dst_h {
            break;
        }
        let s0 = y * src_stride;
        let d0 = dy * dst_stride + ox * 4;
        if s0 + copy_w * 4 <= src.len() && d0 + copy_w * 4 <= dst.len() {
            dst[d0..d0 + copy_w * 4].copy_from_slice(&src[s0..s0 + copy_w * 4]);
        }
    }
}

/// Rotate a BGRA frame by `turns` quarter-turns clockwise (1, 2, or 3) into a
/// new buffer. Source is `sw`×`sh` with `stride` bytes/row. Returns dest (w, h):
/// 90°/270° swap the dimensions, 180° keeps them. Used for rotated displays.
fn rotate_bgra_turns(
    src: &[u8],
    stride: usize,
    sw: usize,
    sh: usize,
    turns: u8,
    dst: &mut Vec<u8>,
) -> (usize, usize) {
    let (dw, dh) = if turns == 2 { (sw, sh) } else { (sh, sw) };
    let dst_stride = dw * 4;
    dst.resize(dst_stride * dh, 0);
    for ys in 0..sh {
        let srow = ys * stride;
        for xs in 0..sw {
            let s = srow + xs * 4;
            if s + 4 > src.len() {
                continue;
            }
            let (xd, yd) = match turns {
                1 => (sh - 1 - ys, xs),          // 90° CW
                2 => (sw - 1 - xs, sh - 1 - ys), // 180°
                _ => (ys, sw - 1 - xs),          // 270° CW (= 90° CCW)
            };
            let d = yd * dst_stride + xd * 4;
            if d + 4 <= dst.len() {
                dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
            }
        }
    }
    (dw, dh)
}

/// Geometry of the display whose logical resolution is `w`×`h`: its virtual-
/// desktop origin (x, y) and rotation (DEVMODE `dmDisplayOrientation`).
/// Matching by resolution avoids depending on display-enumeration order.
#[cfg(windows)]
fn display_geometry(w: u16, h: u16) -> (i32, i32, u32) {
    let all = all_display_geometry();
    for g in &all {
        if g.2 == w && g.3 == h {
            return (g.0, g.1, g.4);
        }
    }
    // A rotated display is duplicated landscape, so its capture size is the
    // transpose of the logical size Windows reports — match that too.
    for g in &all {
        if g.2 == h && g.3 == w {
            return (g.0, g.1, g.4);
        }
    }
    (0, 0, 0)
}

#[cfg(not(windows))]
fn display_geometry(_w: u16, _h: u16) -> (i32, i32, u32) {
    (0, 0, 0)
}

/// All attached displays' geometry: (pos_x, pos_y, logical_w, logical_h,
/// orientation). Orientation is the DEVMODE `dmDisplayOrientation` (0/1/2/3).
#[cfg(windows)]
fn all_display_geometry() -> Vec<(i32, i32, u16, u16, u32)> {
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsExW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, ENUM_CURRENT_SETTINGS,
    };
    let mut out = Vec::new();
    unsafe {
        let mut i = 0u32;
        loop {
            let mut dd: DISPLAY_DEVICEW = std::mem::zeroed();
            dd.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(std::ptr::null(), i, &mut dd, 0) == 0 {
                break;
            }
            i += 1;
            if dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
                continue;
            }
            let mut dm: DEVMODEW = std::mem::zeroed();
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsExW(dd.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm, 0) == 0
            {
                continue;
            }
            let pos = dm.Anonymous1.Anonymous2.dmPosition;
            let orient = dm.Anonymous1.Anonymous2.dmDisplayOrientation;
            out.push((pos.x, pos.y, dm.dmPelsWidth as u16, dm.dmPelsHeight as u16, orient));
        }
    }
    out
}

#[cfg(not(windows))]
fn all_display_geometry() -> Vec<(i32, i32, u16, u16, u32)> {
    Vec::new()
}

/// Bounding box of the whole virtual desktop, if it can be determined.
fn virtual_desktop_dims() -> Option<(u16, u16)> {
    let g = all_display_geometry();
    if g.is_empty() {
        return None;
    }
    let minx = g.iter().map(|x| x.0).min().unwrap();
    let miny = g.iter().map(|x| x.1).min().unwrap();
    let maxx = g.iter().map(|x| x.0 + x.2 as i32).max().unwrap();
    let maxy = g.iter().map(|x| x.1 + x.3 as i32).max().unwrap();
    Some(((maxx - minx).max(1) as u16, (maxy - miny).max(1) as u16))
}

fn new_capturer(monitor: usize) -> Result<Capturer> {
    let all = Display::all().context("cannot enumerate displays")?;
    if all.is_empty() {
        anyhow::bail!("no displays found");
    }
    let idx = monitor.min(all.len() - 1);
    let display = all
        .into_iter()
        .nth(idx)
        .context("display index out of range")?;
    Capturer::new(display).context("failed to start screen capturer")
}
