//! The capture thread: duplicate → compose → (NV12 → encode) and readback.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use collabvnc_vnc::Surface;
use tokio::sync::watch;
use tracing::{debug, error, info, warn};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT,
    D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

use super::compose::Compositor;
use super::convert::Nv12;
use super::dupl::Duplicator;
use super::gpu::{self, Gpu};
use super::mfenc::MfEncoder;
use super::{com_init, Mt};
use crate::capture::UNIFIED;
use crate::video::VideoSink;

/// How long to wait for a still screen to change before checking whether a
/// viewer wants a keyframe or the target changed.
const IDLE_MS: u32 = 100;

/// Start capturing on the GPU. Returns once the first capture session is
/// running, or with the reason it couldn't start — the caller then falls back
/// to CPU capture. Later failures (a mode change, the secure desktop) are
/// retried here and never reach the caller.
#[allow(clippy::too_many_arguments)]
pub fn spawn_capture(
    surface: Arc<Mutex<Surface>>,
    frame_tx: watch::Sender<u64>,
    fps: u32,
    monitor: Arc<AtomicUsize>,
    rotate_cw: bool,
    mon_pos: Arc<crate::MonitorPos>,
    video: Option<VideoSink>,
    video_kbps: u32,
) -> Result<()> {
    let (init_tx, init_rx) = mpsc::sync_channel::<std::result::Result<(), String>>(1);
    std::thread::Builder::new()
        .name("gpu-capture".into())
        .spawn(move || {
            com_init();
            let mut pump = Pump {
                surface: surface.clone(),
                feed: Readback::spawn(surface, frame_tx),
                fps: fps.max(1),
                rotate_cw,
                mon_pos,
                video,
                video_kbps,
                gpu: None,
                encoder: None,
                encoder_failed: None,
                init: Some(init_tx),
            };
            let mut backoff = Duration::from_millis(500);
            let mut unified_failures = 0;
            let mut waiting = false;
            loop {
                // With full access, capture whichever desktop is showing: the
                // lock screen and UAC prompts are on their own (Winlogon), and
                // switching to it ends the duplication, which lands back here.
                super::service::follow_input_desktop(false);
                let target = monitor.load(Ordering::Relaxed);
                match pump.run(target, &monitor) {
                    End::TargetChanged => {
                        backoff = Duration::from_millis(500);
                        unified_failures = 0;
                    }
                    // Windows won't show this desktop to us yet: the sign-in
                    // screen while the computer starts, or a switch between
                    // desktops. It passes, so keep asking. Giving up here once
                    // left a server started at boot black for good, and CPU
                    // capture asks the same way, so it's no way out.
                    End::Denied(why) => {
                        if let Some(init) = pump.init.take() {
                            let _ = init.send(Ok(()));
                        }
                        if !waiting {
                            warn!("GPU capture: {why}; trying again every second until Windows allows it");
                            waiting = true;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                    End::Failed { why, had_frames } => {
                        if let Some(init) = pump.init.take() {
                            let _ = init.send(Err(why));
                            return; // never started: the caller falls back
                        }
                        error!("GPU capture: {why}");
                        if had_frames {
                            backoff = Duration::from_millis(500);
                            unified_failures = 0;
                        } else if target == UNIFIED {
                            // Entire-desktop duplication that keeps failing
                            // before a single frame: fall back to one display.
                            unified_failures += 1;
                            if unified_failures >= 3 {
                                warn!("entire-desktop capture keeps failing; falling back to the primary display");
                                monitor.store(0, Ordering::Relaxed);
                                unified_failures = 0;
                            }
                        }
                        std::thread::sleep(backoff);
                        backoff = (backoff * 2).min(Duration::from_secs(10));
                    }
                }
                waiting = false;
            }
        })
        .context("could not start the capture thread")?;
    match init_rx.recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(why)) => bail!(why),
        Err(_) => bail!("the capture thread exited during startup"),
    }
}

enum End {
    TargetChanged,
    Failed { why: String, had_frames: bool },
    /// Windows refused access to the desktop that's showing.
    Denied(String),
}

/// One display in the current capture, and where it goes in the frame.
struct Source {
    dup: Duplicator,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    turns: u32,
}

/// Capture-thread state that survives a target switch.
struct Pump {
    /// Only read for its viewer count: the readback thread owns the updates.
    surface: Arc<Mutex<Surface>>,
    feed: Readback,
    fps: u32,
    rotate_cw: bool,
    mon_pos: Arc<crate::MonitorPos>,
    video: Option<VideoSink>,
    video_kbps: u32,
    gpu: Option<Arc<Mt<Gpu>>>,
    encoder: Option<MfEncoder>,
    /// The size an encoder couldn't be created at, so it isn't retried on
    /// every frame of the same size.
    encoder_failed: Option<(u32, u32)>,
    /// Told once whether the first session started.
    init: Option<mpsc::SyncSender<std::result::Result<(), String>>>,
}

impl Pump {
    fn run(&mut self, target: usize, monitor: &AtomicUsize) -> End {
        let fail = |why: String| End::Failed { why, had_frames: false };
        // The picture setting: its frame rate for this run. A change restarts
        // the run, and the encoder with it, at the new rate and bitrate.
        let tuning = crate::video::tuning();
        let generation = tuning.generation();
        self.fps = tuning.fps().max(1);
        let all = match gpu::outputs() {
            Ok(v) if !v.is_empty() => v,
            Ok(_) => return fail("no displays found".into()),
            Err(e) => return fail(format!("{e:#}")),
        };
        let chosen: Vec<&gpu::Output> = if target == UNIFIED {
            all.iter().collect()
        } else {
            vec![&all[target.min(all.len() - 1)]]
        };
        if chosen.iter().any(|o| o.adapter_luid != chosen[0].adapter_luid) {
            return fail("the displays are on different GPUs".into());
        }

        // One device per adapter, kept across target switches.
        if !self.gpu.as_ref().is_some_and(|g| g.is_on(chosen[0])) {
            self.encoder = None;
            self.encoder_failed = None;
            self.gpu = None;
            match Gpu::new(chosen[0]) {
                Ok(g) => self.gpu = Some(Arc::new(Mt(g))),
                Err(e) => return fail(format!("{e:#}")),
            }
        }
        let gpu = self.gpu.clone().expect("set above");

        let ox = chosen.iter().map(|o| o.x).min().unwrap();
        let oy = chosen.iter().map(|o| o.y).min().unwrap();
        let width = (chosen.iter().map(|o| o.x + o.w as i32).max().unwrap() - ox).max(1) as u32;
        let height = (chosen.iter().map(|o| o.y + o.h as i32).max().unwrap() - oy).max(1) as u32;

        let mut sources = Vec::with_capacity(chosen.len());
        for o in &chosen {
            match Duplicator::new(&o.output, &gpu.device) {
                Ok(dup) => sources.push(Source {
                    dup,
                    x: o.x - ox,
                    y: o.y - oy,
                    w: o.w,
                    h: o.h,
                    turns: o.turns(self.rotate_cw),
                }),
                Err(e) if e.downcast_ref::<windows::core::Error>().is_some_and(|w| w.code() == E_ACCESSDENIED) => {
                    return End::Denied(format!("{e:#}"));
                }
                Err(e) => return fail(format!("{e:#}")),
            }
        }
        let comp = match Compositor::new(&gpu, width, height) {
            Ok(c) => c,
            Err(e) => return fail(format!("{e:#}")),
        };

        // Publish where the framebuffer sits on the desktop: input adds this
        // origin, and clients draw the desktop map from it.
        self.mon_pos.x.store(ox, Ordering::Relaxed);
        self.mon_pos.y.store(oy, Ordering::Relaxed);
        self.mon_pos.w.store(width, Ordering::Relaxed);
        self.mon_pos.h.store(height, Ordering::Relaxed);
        self.mon_pos.unified.store(target == UNIFIED, Ordering::Relaxed);
        info!(
            "GPU capture ({}): {} → {}x{} at desktop {},{}{}",
            gpu.name,
            if target == UNIFIED { format!("the entire desktop ({} displays)", chosen.len()) } else { format!("display {target}") },
            width,
            height,
            ox,
            oy,
            chosen
                .iter()
                .filter(|o| o.rotation_degrees() != 0)
                .map(|o| format!(", one rotated {}°", o.rotation_degrees()))
                .collect::<String>(),
        );
        if let Some(init) = self.init.take() {
            let _ = init.send(Ok(()));
        }

        let mut session = Session { gpu, comp, nv12: None, width, height, got_frame: false, surface_current: false };
        let interval = Duration::from_secs_f64(1.0 / self.fps as f64);
        let wait_ms = (interval.as_millis() as u32).max(1);
        let mut last = Instant::now() - interval;
        let (mut frames, mut stat_at) = (0u32, Instant::now());
        loop {
            if monitor.load(Ordering::Relaxed) != target {
                return End::TargetChanged;
            }
            if tuning.generation() != generation {
                self.encoder = None;
                self.encoder_failed = None;
                return End::TargetChanged;
            }
            // Cap the rate at `fps`.
            let since = last.elapsed();
            if since < interval {
                std::thread::sleep(interval - since);
            }
            let mut any = false;
            for (i, s) in sources.iter().enumerate() {
                // Block on the first display only; the rest are polled.
                let timeout = match (i, sources.len()) {
                    (0, 1) => IDLE_MS,
                    (0, _) => wait_ms,
                    _ => 0,
                };
                match s.dup.acquire(timeout) {
                    Ok(Some(f)) => {
                        if let Err(e) = session.comp.draw(&session.gpu, &f.tex, s.x, s.y, s.w, s.h, s.turns) {
                            return End::Failed { why: format!("{e:#}"), had_frames: session.got_frame };
                        }
                        any = true;
                    }
                    Ok(None) => {}
                    Err(e) => return End::Failed { why: format!("{e:#}"), had_frames: session.got_frame },
                }
            }
            if any {
                last = Instant::now();
                session.got_frame = true;
                frames += 1;
                self.deliver(&mut session);
            } else {
                self.idle_keyframe(&mut session);
            }
            if stat_at.elapsed() >= Duration::from_secs(5) {
                debug!("GPU capture: {:.1} frames/s", frames as f64 / stat_at.elapsed().as_secs_f64());
                frames = 0;
                stat_at = Instant::now();
            }
        }
    }

    /// A new frame: encode it if anyone is watching, and read it back for the
    /// VNC and tile path if anyone is using that.
    fn deliver(&mut self, s: &mut Session) {
        let force = self.video.as_ref().is_some_and(|v| v.has_viewers() && v.take_key_request());
        self.encode(s, force);
        s.surface_current = false;
        self.read_back(s);
    }

    /// Nothing changed. If a viewer is waiting for a keyframe — one just
    /// joined a still screen — encode the current frame as one; if a tile
    /// viewer just joined, bring the surface up to date.
    fn idle_keyframe(&mut self, s: &mut Session) {
        if !s.got_frame {
            return;
        }
        if self.video.as_ref().is_some_and(|v| v.has_viewers() && v.take_key_request()) {
            self.encode(s, true);
        }
        self.read_back(s);
    }

    /// Copy the frame to the CPU surface, unless it's already there or no VNC
    /// or browser-tile client is connected to read it. The copy and the
    /// per-tile diff are the costliest part of the pipeline at large sizes, so
    /// an idle server, or one serving only video, skips them.
    fn read_back(&mut self, s: &mut Session) {
        if s.surface_current || self.surface.lock().unwrap().viewers() == 0 {
            return;
        }
        self.feed.push(&s.gpu, &s.comp.target, s.width, s.height, s.comp.width, s.comp.height);
        s.surface_current = true;
    }

    fn encode(&mut self, s: &mut Session, force_key: bool) {
        let Some(sink) = self.video.as_ref() else { return };
        if !sink.has_viewers() {
            return;
        }
        let (w, h) = (s.comp.width, s.comp.height);
        if self.encoder.as_ref().is_some_and(|e| (e.info.width, e.info.height) != (w, h)) {
            self.encoder = None;
        }
        if self.encoder.is_none() {
            if self.encoder_failed == Some((w, h)) {
                return;
            }
            // `--video-kbps` when given, otherwise the picture setting's.
            let kbps = if self.video_kbps > 0 { self.video_kbps } else { crate::video::tuning().kbps(w, h, self.fps) };
            match MfEncoder::new(&s.gpu, w, h, self.fps, kbps, sink.clone()) {
                Ok(e) => {
                    self.encoder = Some(e);
                    self.encoder_failed = None;
                }
                Err(e) => {
                    error!("H.264 encoder: {e:#} — browser clients fall back to tiles");
                    self.encoder_failed = Some((w, h));
                    return;
                }
            }
        }
        if s.nv12.is_none() {
            match Nv12::new(&s.gpu, &s.comp.target, w, h, self.fps) {
                Ok(c) => s.nv12 = Some(c),
                Err(e) => {
                    error!("NV12 conversion: {e:#} — browser clients fall back to tiles");
                    self.encoder = None;
                    self.encoder_failed = Some((w, h));
                    return;
                }
            }
        }
        let (Some(conv), Some(enc)) = (s.nv12.as_mut(), self.encoder.as_mut()) else { return };
        let r = conv.convert(&s.gpu).and_then(|tex| enc.encode(&tex, force_key));
        if let Err(e) = r {
            warn!("{e:#}");
        }
    }
}

/// One capture session's GPU objects.
struct Session {
    gpu: Arc<Mt<Gpu>>,
    comp: Compositor,
    nv12: Option<Nv12>,
    /// The frame's real size; `comp` may be a pixel bigger (even sizes).
    width: u32,
    height: u32,
    got_frame: bool,
    /// The surface already holds the current frame.
    surface_current: bool,
}

/// A frame copied to a CPU-readable texture, waiting to be read.
struct Job {
    gpu: Arc<Mt<Gpu>>,
    tex: Arc<Mt<ID3D11Texture2D>>,
    width: u32,
    height: u32,
}

/// Feeds the shared surface for the VNC and tile encoders. The capture thread
/// queues a GPU copy into a staging texture and moves on; this thread waits
/// for the copy, then diffs the pixels into the surface. Latest wins: a frame
/// it hasn't reached yet is replaced by a newer one rather than queued.
struct Readback {
    slot: Arc<(Mutex<Option<Job>>, Condvar)>,
    ring: Vec<Arc<Mt<ID3D11Texture2D>>>,
    /// Size and device of the textures in `ring`. Holding the device also
    /// keeps its address from being reused by a new one.
    ring_for: Option<(u32, u32, Arc<Mt<Gpu>>)>,
}

impl Readback {
    fn spawn(surface: Arc<Mutex<Surface>>, frame_tx: watch::Sender<u64>) -> Self {
        let slot = Arc::new((Mutex::new(None::<Job>), Condvar::new()));
        let theirs = slot.clone();
        let spawned = std::thread::Builder::new().name("gpu-readback".into()).spawn(move || loop {
            let job = {
                let (lock, ready) = &*theirs;
                let mut next = lock.lock().unwrap();
                while next.is_none() {
                    next = ready.wait(next).unwrap();
                }
                next.take().expect("checked above")
            };
            read_into(&surface, &frame_tx, &job);
        });
        if let Err(e) = spawned {
            error!("could not start the readback thread: {e}");
        }
        Self { slot, ring: Vec::new(), ring_for: None }
    }

    fn push(&mut self, gpu: &Arc<Mt<Gpu>>, src: &ID3D11Texture2D, width: u32, height: u32, tw: u32, th: u32) {
        let current = self
            .ring_for
            .as_ref()
            .is_some_and(|(w, h, g)| (*w, *h) == (tw, th) && Arc::ptr_eq(g, gpu));
        if !current {
            self.ring.clear();
            for _ in 0..3 {
                match staging(&gpu.0, tw, th) {
                    Ok(t) => self.ring.push(Arc::new(Mt(t))),
                    Err(e) => {
                        error!("readback texture: {e:#}");
                        return;
                    }
                }
            }
            self.ring_for = Some((tw, th, gpu.clone()));
        }
        // A texture nobody else holds: not queued, not being read.
        let Some(tex) = self.ring.iter().find(|t| Arc::strong_count(t) == 1).cloned() else { return };
        {
            let _lock = gpu.lock();
            // SAFETY: same-size, same-format textures on one device.
            unsafe { gpu.ctx.CopyResource(&tex.0, src) };
        }
        let (lock, ready) = &*self.slot;
        *lock.lock().unwrap() = Some(Job { gpu: gpu.clone(), tex, width, height });
        ready.notify_one();
    }
}

fn staging(gpu: &Gpu, width: u32, height: u32) -> Result<ID3D11Texture2D> {
    let mut tex = None;
    // SAFETY: descriptor and out-pointer are valid for the call.
    unsafe {
        gpu.device.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            },
            None,
            Some(&mut tex),
        )?;
    }
    tex.context("no staging texture")
}

/// Wait for a queued copy to land, then diff it into the surface and wake the
/// VNC and tile encoders if anything changed.
fn read_into(surface: &Mutex<Surface>, frame_tx: &watch::Sender<u64>, job: &Job) {
    if job.width == 0 || job.height == 0 || job.width > u16::MAX as u32 || job.height > u16::MAX as u32 {
        return;
    }
    let gpu = &job.gpu;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // Poll rather than block: a blocking Map would hold the device lock while
    // the copy finishes, stalling capture and encoding meanwhile.
    loop {
        let r = {
            let _lock = gpu.lock();
            // SAFETY: a staging texture on this device; `mapped` outlives the call.
            unsafe { gpu.ctx.Map(&job.tex.0, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped)) }
        };
        match r {
            Ok(()) => break,
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => {
                warn!("reading the frame back: {e}");
                return;
            }
        }
    }
    let stride = mapped.RowPitch as usize;
    // SAFETY: mapped for reading until the Unmap below; `stride * height`
    // bytes lie within the mapping.
    let changed = !mapped.pData.is_null() && {
        let pixels = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, stride * job.height as usize) };
        surface.lock().unwrap().update_bgra(pixels, stride, job.width as u16, job.height as u16)
    };
    {
        let _lock = gpu.lock();
        // SAFETY: pairs with the successful Map above.
        unsafe { gpu.ctx.Unmap(&job.tex.0, 0) };
    }
    if changed {
        let seq = surface.lock().unwrap().seq();
        let _ = frame_tx.send(seq);
    }
}
