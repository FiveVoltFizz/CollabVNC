//! ScreenCaptureKit capture, feeding the hardware encoder and the CPU surface.
//!
//! Each captured display is a ScreenCaptureKit stream delivering BGRA,
//! IOSurface-backed pixel buffers on a dispatch queue. A pump thread takes
//! them and, per frame:
//!
//!   1. entire-desktop mode with several displays: composites them into one
//!      frame with Metal (`composite`);
//!   2. if anyone is watching video, hands the frame to VideoToolbox
//!      (`encode`) — GPU surface in, H.264 out, no readback;
//!   3. hands it to a separate thread that updates the shared `Surface` the
//!      VNC and browser-tile paths diff and compress, by locking the same buffer
//!      for reading. On Apple silicon that's unified memory, not a copy. It has
//!      its own thread because that diff still costs several milliseconds on a
//!      large frame, and in line with the encode it would cap the hardware
//!      video at the CPU's pace. It only runs while something reads the
//!      surface (`SurfaceFeed`): video viewers alone never pay for it.
//!
//! ScreenCaptureKit only delivers a frame when something changed, so a static
//! screen costs nothing. The flip side is that a viewer joining a static
//! screen would wait forever for a keyframe; the pump re-encodes the last
//! frame as a keyframe when one is asked for and nothing new arrives.
//!
//! While the display sleeps there's nothing to capture, and for a while after
//! it wakes ScreenCaptureKit is unreliable: calls hang, and a stream can start
//! without an error yet never deliver a frame (the server once served an
//! hours-old picture that way). So the pump waits for a waking display to
//! settle, stops any stream whose start finishes after it gave up on it, and
//! restarts a new stream that sends nothing at all within a few seconds, or a
//! running one that stays quiet after a key press, click or scroll.
//! COLLABVNC_CAPTURE_TRACE=1 logs what the streams deliver every 10 s.
//!
//! Needs macOS 12.3 (ScreenCaptureKit) and the Screen Recording permission.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use collabvnc_vnc::Surface;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, CVPixelBuffer, CVPixelBufferGetBaseAddress,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream,
    SCStreamConfiguration, SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput,
    SCStreamOutputType,
};
use tokio::sync::watch;
use tracing::{error, info, warn};

use super::composite::{Compositor, Placed};
use super::display::{self, Disp, Plan, UNIFIED};
use super::encode::HwEncoder;
use crate::video::VideoSink;

/// How long the pump waits for a frame before checking for a monitor switch
/// or a pending keyframe request on a static screen.
const IDLE_TICK: Duration = Duration::from_millis(100);
/// How long a stream may go without a new frame, after a key press, click or
/// scroll that likely changed the screen, before it's taken to have stalled.
const STALL: Duration = Duration::from_secs(15);
/// A new stream sends its first frame straight away. One that has sent
/// nothing at all after this long never will: ScreenCaptureKit can start a
/// stream that delivers nothing, without an error, while the display is
/// still waking up.
const FIRST_FRAME: Duration = Duration::from_secs(5);
/// After a failure (most often the display sleeping), wait this long more
/// before starting again, so a waking display has settled first.
const SETTLE: Duration = Duration::from_millis(1500);
/// Why capture can't run while the display is asleep or the lid is shut.
const NO_DISPLAYS: &str = "no displays found (the display is asleep or the lid is closed)";
/// ScreenCaptureKit not answering at all, which it does for a while after the
/// display wakes.
const NO_ANSWER: &str = "ScreenCaptureKit didn't answer";

/// Retained frames handed from ScreenCaptureKit's queue to the pump thread.
struct Frame {
    display: usize,
    buffer: CFRetained<CVPixelBuffer>,
}

// SAFETY: a CVPixelBuffer is a thread-safe, reference-counted CoreVideo object;
// moving the reference between threads is what ScreenCaptureKit itself does.
unsafe impl Send for Frame {}

enum Event {
    Frame(Frame),
    Stopped(String),
}

/// What a stream has delivered, counted by frame status, to tell a stream
/// that has really stopped from one that's only showing a still screen.
/// ScreenCaptureKit tags every sample: complete (a new image), idle (nothing
/// changed), blank, suspended, started or stopped.
#[derive(Default)]
struct StreamStats {
    /// Indexed by SCFrameStatus (0 complete … 5 stopped); 6 = no status.
    by_status: [AtomicU64; 7],
    /// When the last sample of any kind arrived, in ms since `epoch()`.
    last_sample_ms: AtomicU64,
}

const STATUS_NAMES: [&str; 7] = ["complete", "idle", "blank", "suspended", "started", "stopped", "no status"];

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

impl StreamStats {
    fn note(&self, status: Option<i64>) {
        let i = match status {
            Some(v @ 0..=5) => v as usize,
            _ => 6,
        };
        self.by_status[i].fetch_add(1, Ordering::Relaxed);
        self.last_sample_ms.store(epoch().elapsed().as_millis() as u64, Ordering::Relaxed);
    }
    fn counts(&self) -> [u64; 7] {
        std::array::from_fn(|i| self.by_status[i].load(Ordering::Relaxed))
    }
    /// How long since the stream delivered anything at all.
    fn quiet_for(&self) -> Duration {
        let last = self.last_sample_ms.load(Ordering::Relaxed);
        epoch().elapsed().saturating_sub(Duration::from_millis(last))
    }
    /// "idle 140, suspended 3; last sample 0.1 s ago": what arrived since
    /// `since` was taken.
    fn summary(&self, since: &[u64; 7]) -> String {
        let now = self.counts();
        let parts: Vec<String> = (0..7)
            .filter(|&i| now[i] > since[i])
            .map(|i| format!("{} {}", STATUS_NAMES[i], now[i] - since[i]))
            .collect();
        let what = if parts.is_empty() { "nothing".to_string() } else { parts.join(", ") };
        if self.last_sample_ms.load(Ordering::Relaxed) == 0 {
            format!("{what}; no sample yet")
        } else {
            format!("{what}; last sample {:.1} s ago", self.quiet_for().as_secs_f64())
        }
    }
}

/// What a stream output object needs: which display it is, where to send, and
/// where to count what arrives.
struct OutputIvars {
    display: usize,
    tx: Sender<Event>,
    stats: Arc<StreamStats>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class does
    // not implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "CollabVNCStreamOutput"]
    #[ivars = OutputIvars]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            let ivars = self.ivars();
            // SAFETY: the sample buffer is valid for the duration of the call.
            let status = unsafe { frame_status(sample) };
            ivars.stats.note(status);
            if status != Some(SCFrameStatus::Complete.0 as i64) {
                return;
            }
            // SAFETY: as above.
            if let Some(buffer) = unsafe { sample.image_buffer() } {
                let _ = ivars.tx.send(Event::Frame(Frame { display: ivars.display, buffer }));
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let why = error.localizedDescription().to_string();
            let _ = self.ivars().tx.send(Event::Stopped(why));
        }
    }
);

impl StreamOutput {
    fn new(display: usize, tx: Sender<Event>, stats: Arc<StreamStats>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { display, tx, stats });
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// The sample's frame status. Only a complete one carries new content;
/// ScreenCaptureKit also emits status-only samples (idle, blank, suspended…)
/// with no image.
unsafe fn frame_status(sample: &CMSampleBuffer) -> Option<i64> {
    let array = unsafe { sample.sample_attachments_array(false) }?;
    if array.count() < 1 {
        return None;
    }
    let first = unsafe { array.value_at_index(0) } as *const CFDictionary;
    if first.is_null() {
        return None;
    }
    // SAFETY: sample attachments are CFString-keyed dictionaries.
    let info: &CFDictionary<CFString, CFType> = unsafe { (*first).cast_unchecked() };
    // The status key is an NSString, toll-free bridged with CFString.
    let key: &CFString = unsafe { &*(SCStreamFrameInfoStatus as *const NSString).cast::<CFString>() };
    info.get(key)?.downcast_ref::<CFNumber>()?.as_i64()
}

/// Holder for values moved out of a completion handler. The values are only
/// touched again on the thread that receives them.
struct SendBox<T>(T);
// SAFETY: see above; the objects inside are thread-safe Objective-C objects.
unsafe impl<T> Send for SendBox<T> {}

/// The displays ScreenCaptureKit is willing to capture. Fails — with
/// ScreenCaptureKit's own message — when Screen Recording isn't granted.
pub(super) fn shareable_displays() -> Result<Vec<Retained<SCDisplay>>, String> {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: the pointers are valid (or null) for the duration of the call.
        let result = match unsafe { content.as_ref() } {
            Some(c) => Ok(unsafe { c.displays() }.to_vec()),
            None => Err(unsafe { error.as_ref() }
                .map(|e| e.localizedDescription().to_string())
                .unwrap_or_else(|| "unknown error".into())),
        };
        let _ = tx.send(SendBox(result));
    });
    // SAFETY: the handler is retained by ScreenCaptureKit until it has run.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(SendBox(r)) => r,
        Err(_) => Err(NO_ANSWER.into()),
    }
}

/// Run an Objective-C call that reports completion through a handler, and
/// wait for it. `None` is success; `Some` is the error message.
pub(super) fn wait_completion(start: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: valid or null for the duration of the call.
        let err = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
        let _ = tx.send(err);
    });
    start(&handler);
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| Some("timed out waiting for ScreenCaptureKit".into()))
}

/// One running display stream. Stops capture when dropped.
struct Capture {
    stream: Retained<SCStream>,
    _output: Retained<StreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let stream = &self.stream;
        // SAFETY: the stream is live; stopping an already-stopped stream is
        // reported through the handler, not undefined.
        if let Some(e) = wait_completion(|h| unsafe { stream.stopCaptureWithCompletionHandler(Some(h)) }) {
            warn!("stopping a capture stream: {}", e);
        }
    }
}

/// Start capturing `display` at `width`×`height` pixels, sending frames tagged
/// with `index` to `tx`.
fn start_stream(
    display: &SCDisplay,
    index: usize,
    width: u32,
    height: u32,
    fps: u32,
    tx: Sender<Event>,
    stats: Arc<StreamStats>,
) -> Result<Capture, String> {
    unsafe {
        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            display,
            &NSArray::new(),
        );
        let config = SCStreamConfiguration::new();
        // Pixel-sized output at the display's own resolution (see display.rs),
        // so ScreenCaptureKit doesn't scale a Retina screen down.
        config.setWidth(width as usize);
        config.setHeight(height as usize);
        config.setPixelFormat(kCVPixelFormatType_32BGRA);
        config.setMinimumFrameInterval(CMTime::new(1, fps.max(1) as i32));
        // A few buffers of slack so a slow consumer drops frames instead of
        // stalling the capture.
        config.setQueueDepth(5);
        // The clients draw their own cursor; Windows capture omits it too.
        config.setShowsCursor(false);

        let output = StreamOutput::new(index, tx, stats);
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            Some(ProtocolObject::from_ref(&*output)),
        );
        let queue = DispatchQueue::new("com.collabvnc.capture", DispatchQueueAttr::SERIAL);
        stream
            .addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
            .map_err(|e| e.localizedDescription().to_string())?;
        // Starting can hang for a while just after the display wakes. If it
        // finishes after we've given up, the stream would capture on with
        // nobody reading it (and every retry adds another), so a late start
        // stops its own stream.
        let (done_tx, done_rx) = mpsc::channel::<Option<String>>();
        let abandoned = Arc::new(AtomicBool::new(false));
        let late = abandoned.clone();
        let late_stream = stream.clone();
        let handler = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: valid or null for the duration of the call.
            let err = error.as_ref().map(|e| e.localizedDescription().to_string());
            if late.load(Ordering::SeqCst) {
                if err.is_none() {
                    info!("screen capture: a start that timed out finished late; stopped that stream");
                    late_stream.stopCaptureWithCompletionHandler(None);
                }
                return;
            }
            let _ = done_tx.send(err);
        });
        stream.startCaptureWithCompletionHandler(Some(&handler));
        match done_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(None) => {}
            Ok(Some(e)) => return Err(e),
            Err(_) => {
                abandoned.store(true, Ordering::SeqCst);
                // It may have finished between the timeout and the flag.
                if let Ok(None) = done_rx.try_recv() {
                    info!("screen capture: a start that timed out finished late; stopped that stream");
                    stream.stopCaptureWithCompletionHandler(None);
                }
                return Err("timed out waiting for ScreenCaptureKit".into());
            }
        }
        Ok(Capture { stream, _output: output, _queue: queue })
    }
}

/// Spawn the capture thread. Captures one display, or every display composited
/// as the entire virtual desktop (`UNIFIED`); switching `monitor` at runtime
/// rebuilds the capture set and the surface follows the new size.
#[allow(clippy::too_many_arguments)]
pub fn spawn_capture(
    surface: Arc<Mutex<Surface>>,
    frame_tx: watch::Sender<u64>,
    fps: u32,
    monitor: Arc<AtomicUsize>,
    mon_pos: Arc<crate::MonitorPos>,
    video: Option<VideoSink>,
    video_kbps: u32,
) {
    let spawned = std::thread::Builder::new().name("sck-capture".into()).spawn(move || {
        // Ask up front, so a denied permission is explained in the log instead
        // of showing up as a capture that silently never starts.
        if !CGPreflightScreenCaptureAccess() {
            warn!(
                "Screen Recording is not granted to this app. macOS will ask now; allow it in \
                 System Settings → Privacy & Security → Screen Recording, then restart the server."
            );
            CGRequestScreenCaptureAccess();
        }
        let mut pump = Pump {
            feed: SurfaceFeed::spawn(surface, frame_tx),
            fps,
            mon_pos,
            video,
            video_kbps,
            encoder: None,
            encoder_failed: None,
            last: None,
            settle: false,
            ran: false,
        };
        let mut backoff = Duration::from_millis(500);
        // The last failure logged, so one that repeats (the display staying
        // off while the lid is shut) is logged once, not on every retry.
        let mut logged: Option<String> = None;
        loop {
            let target = monitor.load(Ordering::Relaxed);
            let end = pump.run(target, &monitor);
            if std::mem::take(&mut pump.ran) {
                logged = None;
                backoff = Duration::from_millis(500);
            }
            match end {
                End::TargetChanged => backoff = Duration::from_millis(500),
                End::Stalled => {
                    warn!("screen capture: restarting it");
                    pump.settle = true;
                    backoff = Duration::from_millis(500);
                }
                End::Failed(why) => {
                    if logged.as_deref() != Some(why.as_str()) {
                        error!("screen capture: {}", why);
                        logged = Some(why.clone());
                    }
                    pump.settle = true;
                    if why == NO_DISPLAYS {
                        // Asleep or lid shut: checking costs nothing, and
                        // capture should be back soon after the display is.
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                    std::thread::sleep(backoff);
                    // Short: after a wake ScreenCaptureKit answers again
                    // within seconds, and every retry waits for it anyway.
                    backoff = (backoff * 2).min(Duration::from_secs(3));
                }
            }
        }
    });
    if let Err(e) = spawned {
        error!("could not start the capture thread: {}", e);
    }
}

enum End {
    TargetChanged,
    Failed(String),
    /// The stream went quiet without an error; start it again straight away.
    Stalled,
}

/// Hands the newest frame to the thread that updates the CPU surface, so the
/// VNC and tile path's per-pixel diffing never holds up the hardware video.
/// Latest wins: a frame the thread hasn't reached yet is replaced by a newer
/// one rather than queued, so it can't fall behind.
///
/// The copy only happens while something reads the surface: a VNC or
/// browser-tile client that's asking for updates, or an agent looking at the
/// screen. A server serving only H.264 video, which on a Retina Mac is the
/// common case, skips it entirely. The thread keeps the newest frame, so a
/// reader that turns up on a still screen gets it within a tick.
struct SurfaceFeed {
    slot: Arc<(Mutex<Option<Frame>>, Condvar)>,
}

impl SurfaceFeed {
    fn spawn(surface: Arc<Mutex<Surface>>, frame_tx: watch::Sender<u64>) -> Self {
        let slot = Arc::new((Mutex::new(None::<Frame>), Condvar::new()));
        let theirs = slot.clone();
        let spawned = std::thread::Builder::new().name("sck-surface".into()).spawn(move || {
            // The newest frame, whether it's in the surface yet, and whether
            // anyone was reading last time round.
            let mut last: Option<Frame> = None;
            let mut copied = false;
            let mut was_read = false;
            loop {
                {
                    let (lock, ready) = &*theirs;
                    let mut next = lock.lock().unwrap();
                    if next.is_none() {
                        // Wake now and then even on a still screen, to notice
                        // a reader turning up.
                        next = ready.wait_timeout(next, IDLE_TICK).unwrap().0;
                    }
                    if let Some(f) = next.take() {
                        last = Some(f);
                        copied = false;
                    }
                }
                let read = surface.lock().unwrap().viewers() > 0;
                // Copy a frame the surface hasn't had, and copy again for a
                // reader that just arrived: writing the frame in (changed or
                // not) is how it learns the surface is current.
                let fresh_reader = read && !was_read;
                was_read = read;
                if read && (!copied || fresh_reader) {
                    if let Some(frame) = &last {
                        update_surface(&surface, &frame_tx, &frame.buffer);
                        copied = true;
                    }
                }
            }
        });
        if let Err(e) = spawned {
            error!("could not start the surface thread: {}", e);
        }
        Self { slot }
    }

    fn push(&self, buffer: CFRetained<CVPixelBuffer>) {
        let (lock, ready) = &*self.slot;
        *lock.lock().unwrap() = Some(Frame { display: 0, buffer });
        ready.notify_one();
    }
}

/// Capture-thread state that survives a monitor switch.
struct Pump {
    feed: SurfaceFeed,
    fps: u32,
    mon_pos: Arc<crate::MonitorPos>,
    video: Option<VideoSink>,
    video_kbps: u32,
    encoder: Option<HwEncoder>,
    /// The size an encoder couldn't be created at, so it isn't retried on
    /// every frame of the same size.
    encoder_failed: Option<(u32, u32)>,
    /// The last frame delivered, for keyframes on a static screen.
    last: Option<CFRetained<CVPixelBuffer>>,
    /// The last run failed: let the displays settle before starting again.
    settle: bool,
    /// The last run got as far as capturing.
    ran: bool,
}

impl Pump {
    /// Capture `target` until the target changes or capture fails.
    fn run(&mut self, target: usize, monitor: &AtomicUsize) -> End {
        // The picture setting: its frame rate for this run. A change restarts
        // the streams and the encoder at the new rate and bitrate.
        let tuning = crate::video::tuning();
        let generation = tuning.generation();
        self.fps = tuning.fps().max(1);
        let chosen: Vec<Disp> = display::chosen(display::displays(), target);
        if chosen.is_empty() {
            return End::Failed(NO_DISPLAYS.into());
        }
        if std::mem::take(&mut self.settle) {
            std::thread::sleep(SETTLE);
            if monitor.load(Ordering::Relaxed) != target {
                return End::TargetChanged;
            }
        }
        let plan = Plan::of(&chosen);
        let (width, height) = (plan.fb_w, plan.fb_h);
        // Publish where the framebuffer sits on the desktop, in points, and how
        // many pixels it has per point: input maps back through both, and
        // clients draw the desktop map from the rectangle.
        self.mon_pos.x.store(plan.x, Ordering::Relaxed);
        self.mon_pos.y.store(plan.y, Ordering::Relaxed);
        self.mon_pos.w.store(plan.w, Ordering::Relaxed);
        self.mon_pos.h.store(plan.h, Ordering::Relaxed);
        self.mon_pos.set_scale(plan.scale);
        self.mon_pos.unified.store(target == UNIFIED, Ordering::Relaxed);

        let shareable = match shareable_displays() {
            Ok(v) => v,
            Err(e) if e == NO_ANSWER => {
                return End::Failed(
                    "ScreenCaptureKit didn't answer when asked for the displays (it's slow for a \
                     while after the display wakes); trying again"
                        .into(),
                )
            }
            Err(e) => {
                return End::Failed(format!(
                    "ScreenCaptureKit won't list displays ({e}). macOS does this when Screen \
                     Recording isn't granted: allow this app in System Settings → Privacy & \
                     Security → Screen Recording, then restart the server."
                ))
            }
        };

        let (tx, rx) = mpsc::channel::<Event>();
        let mut streams = Vec::with_capacity(chosen.len());
        let stats: Vec<Arc<StreamStats>> = chosen.iter().map(|_| Arc::default()).collect();
        for (i, d) in chosen.iter().enumerate() {
            // SAFETY: plain property read on a live object.
            let Some(sc) = shareable.iter().find(|s| unsafe { s.displayID() } == d.id) else {
                return End::Failed(format!("display {} isn't available to ScreenCaptureKit", d.id));
            };
            let (w, h) = d.capture_size(plan.scale);
            match start_stream(sc, i, w, h, self.fps, tx.clone(), stats[i].clone()) {
                Ok(c) => streams.push(c),
                Err(e) => return End::Failed(format!("couldn't start capturing display {}: {}", d.id, e)),
            }
        }
        drop(tx); // the streams hold the only senders now

        // Several displays → composite them on the GPU. One display, even in
        // entire-desktop mode, needs no compositing at all.
        let mut compositor = if chosen.len() > 1 {
            match Compositor::new() {
                Ok(c) => Some(c),
                Err(e) => return End::Failed(format!("Metal compositor: {e:#}")),
            }
        } else {
            None
        };
        info!(
            "ScreenCaptureKit: capturing {} → {}x{} px (@{}x) at desktop {},{}{}",
            if target == UNIFIED { "the entire desktop".to_string() } else { format!("display {}", target) },
            width,
            height,
            plan.scale,
            plan.x,
            plan.y,
            if compositor.is_some() { format!(" ({} displays, Metal composite)", chosen.len()) } else { String::new() }
        );
        if let Some(native) = plan.capped_from {
            info!(
                "  scaled down from @{}x ({}x{} px) to stay within ~4K, the most hardware H.264 \
                 encoders and decoders take; COLLABVNC_SCALE={} keeps full resolution",
                native,
                (plan.w as f64 * native).round(),
                (plan.h as f64 * native).round(),
                native
            );
        }

        let mut latest: Vec<Option<CFRetained<CVPixelBuffer>>> = vec![None; chosen.len()];
        // ScreenCaptureKit can stop sending frames without reporting an error
        // (seen after the display sleeps and wakes): the server would serve
        // the last picture forever. A still screen sends nothing either, so a
        // quiet stream only counts as stalled when there's been input since
        // its last frame, which nearly always changes the screen.
        let started = Instant::now();
        let mut last_frame = started;
        // What each stream had delivered at the last frame, for the stall log.
        let mut at_frame: Vec<[u64; 7]> = stats.iter().map(|s| s.counts()).collect();
        // COLLABVNC_CAPTURE_TRACE=1 logs what the streams deliver every 10 s.
        let trace = std::env::var_os("COLLABVNC_CAPTURE_TRACE").is_some_and(|v| v != "0");
        let mut traced_at = started;
        let mut traced: Vec<[u64; 7]> = at_frame.clone();
        let mut first_seen = false;
        self.ran = true;
        loop {
            if trace && traced_at.elapsed() >= Duration::from_secs(10) {
                for (i, s) in stats.iter().enumerate() {
                    info!("capture trace, stream {i}: {}", s.summary(&traced[i]));
                    traced[i] = s.counts();
                }
                traced_at = Instant::now();
            }
            if monitor.load(Ordering::Relaxed) != target {
                return End::TargetChanged;
            }
            if tuning.generation() != generation {
                self.encoder = None;
                self.encoder_failed = None;
                return End::TargetChanged;
            }
            match rx.recv_timeout(IDLE_TICK) {
                Ok(first) => {
                    // Take everything that's queued and process the newest of
                    // each display once: no point compositing stale frames.
                    for ev in std::iter::once(first).chain(rx.try_iter()) {
                        match ev {
                            Event::Frame(f) => latest[f.display] = Some(f.buffer),
                            Event::Stopped(why) => return End::Failed(format!("capture stopped: {why}")),
                        }
                    }
                    let frame = match compositor.as_mut() {
                        None => match latest[0].take() {
                            Some(f) => f,
                            None => continue,
                        },
                        Some(comp) => {
                            let placed: Vec<Placed<'_>> = chosen
                                .iter()
                                .zip(&latest)
                                .filter_map(|(d, f)| {
                                    let (x, y) = plan.offset(d);
                                    f.as_deref().map(|frame| Placed { frame, x, y })
                                })
                                .collect();
                            match comp.composite(width as usize, height as usize, &placed) {
                                Ok(f) => f,
                                Err(e) => return End::Failed(format!("{e:#}")),
                            }
                        }
                    };
                    self.deliver(frame);
                    last_frame = Instant::now();
                    for (i, s) in stats.iter().enumerate() {
                        at_frame[i] = s.counts();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.idle_keyframe();
                    // Every stream has to send something soon after it starts.
                    if !first_seen {
                        if stats.iter().all(|s| s.counts().iter().sum::<u64>() > 0) {
                            first_seen = true;
                        } else if started.elapsed() > FIRST_FRAME {
                            warn!(
                                "screen capture: a new stream sent nothing in {} s (the display may still \
                                 be waking)",
                                FIRST_FRAME.as_secs()
                            );
                            return End::Stalled;
                        }
                    }
                    let quiet = last_frame.elapsed();
                    if quiet > STALL
                        && crate::usage::idle::since_last_action().is_some_and(|i| i + Duration::from_secs(1) < quiet)
                    {
                        let what: Vec<String> =
                            stats.iter().zip(&at_frame).map(|(s, base)| s.summary(base)).collect();
                        warn!(
                            "screen capture: no new frame for {} s after a key press, click or scroll \
                             ({} s since the stream started); since the last frame: {}",
                            quiet.as_secs(),
                            started.elapsed().as_secs(),
                            what.join(" | ")
                        );
                        return End::Stalled;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return End::Failed("all capture streams ended".into());
                }
            }
        }
        // `streams` drops here on every return path, stopping capture.
    }

    /// One new frame: encode it if anyone is watching, and pass it on for the
    /// surface. The encode is only a submission — VideoToolbox runs it.
    fn deliver(&mut self, frame: CFRetained<CVPixelBuffer>) {
        let force = self.video.as_ref().is_some_and(|v| v.has_viewers() && v.take_key_request());
        self.encode(&frame, force);
        self.feed.push(frame.clone());
        self.last = Some(frame);
    }

    /// Nothing new arrived. If a viewer is waiting for a keyframe — one just
    /// joined a static screen — re-encode the last frame as one.
    fn idle_keyframe(&mut self) {
        let Some(last) = self.last.clone() else { return };
        if self.video.as_ref().is_some_and(|v| v.has_viewers() && v.take_key_request()) {
            self.encode(&last, true);
        }
    }

    fn encode(&mut self, frame: &CVPixelBuffer, force_key: bool) {
        let Some(sink) = self.video.as_ref() else { return };
        if !sink.has_viewers() {
            return;
        }
        let (w, h) = (CVPixelBufferGetWidth(frame) as u32, CVPixelBufferGetHeight(frame) as u32);
        // A new size (display switch, resolution change) needs a new session.
        if self.encoder.as_ref().is_some_and(|e| (e.info.width, e.info.height) != (w, h)) {
            self.encoder = None;
        }
        if self.encoder.is_none() && self.encoder_failed != Some((w, h)) {
            // `--video-kbps` when given, otherwise the picture setting's.
            let kbps = if self.video_kbps > 0 { self.video_kbps } else { crate::video::tuning().kbps(w, h, self.fps) };
            match HwEncoder::new(w, h, self.fps, kbps, sink.clone()) {
                Ok(e) => {
                    self.encoder = Some(e);
                    self.encoder_failed = None;
                }
                Err(e) => {
                    error!("hardware video encoder: {e:#} — browser clients fall back to tiles");
                    self.encoder_failed = Some((w, h));
                }
            }
        }
        if let Some(enc) = self.encoder.as_mut() {
            if let Err(e) = enc.encode(frame, force_key) {
                warn!("{e:#}");
            }
        }
    }

}

/// Copy a frame into the shared surface for the VNC and tile encoders, and
/// wake them if anything changed.
fn update_surface(surface: &Mutex<Surface>, frame_tx: &watch::Sender<u64>, frame: &CVPixelBuffer) {
    let (w, h) = (CVPixelBufferGetWidth(frame), CVPixelBufferGetHeight(frame));
    if w == 0 || h == 0 || w > u16::MAX as usize || h > u16::MAX as usize {
        return;
    }
    // SAFETY: the buffer is locked for reading for as long as the slice is
    // used, and the slice covers exactly `bytes_per_row * height` bytes.
    let changed = unsafe {
        if CVPixelBufferLockBaseAddress(frame, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return;
        }
        let base = CVPixelBufferGetBaseAddress(frame) as *const u8;
        let stride = CVPixelBufferGetBytesPerRow(frame);
        let changed = !base.is_null() && {
            let pixels = std::slice::from_raw_parts(base, stride * h);
            surface.lock().unwrap().update_bgra(pixels, stride, w as u16, h as u16)
        };
        CVPixelBufferUnlockBaseAddress(frame, CVPixelBufferLockFlags::ReadOnly);
        changed
    };
    if changed {
        let seq = surface.lock().unwrap().seq();
        let _ = frame_tx.send(seq);
    }
}
