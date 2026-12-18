//! macOS audio capture: the computer's sound through ScreenCaptureKit.
//!
//! A ScreenCaptureKit stream of its own, separate from the screen streams in
//! `sck`: it delivers audio only, on its own dispatch queue, and is started and
//! stopped by its own thread ("audio-capture"). The screen capture, the Metal
//! compositor and the VideoToolbox encoder never see it, so it can't change
//! the video stream's settings or hold up a frame.
//!
//! ScreenCaptureKit insists on a video configuration even for audio, so the
//! stream asks for a 2×2 picture once a second and throws it away. Audio is
//! everything the Mac plays except this server's own sound
//! (`excludesCurrentProcessAudio`), as 32-bit float at 48 kHz, which is mixed
//! down to stereo or mono 16-bit PCM in 20 ms packets, the same as Windows.
//!
//! It runs only while someone listens: with no listeners the stream is
//! stopped and the thread checks back every 200 ms.
//!
//! Needs macOS 13 (audio in ScreenCaptureKit) and the Screen Recording
//! permission ("Screen & System Audio Recording" on macOS 15), which the
//! screen capture already asks for.

use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass};
use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM, AudioBuffer,
    AudioBufferList,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer, CMTime,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType,
};
use tracing::{info, warn};

use super::sck::{shareable_displays, wait_completion};
use crate::audio::{AudioFormat, AudioPacket, AudioSink, Downmix};

/// What the stream is asked for. ScreenCaptureKit delivers 32-bit float.
const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u32 = 2;
/// Length of one packet sent to listeners.
const PACKET_MS: u32 = 20;
/// The most buffers an AudioBufferList from ScreenCaptureKit can have here
/// (one per channel when non-interleaved).
const MAX_BUFFERS: usize = 8;

/// Start the capture thread. It idles until `sink` has a listener.
pub fn spawn_capture(sink: AudioSink, mono: bool) {
    let spawned = std::thread::Builder::new()
        .name("audio-capture".into())
        .spawn(move || capture_thread(sink, mono));
    if let Err(e) = spawned {
        warn!("audio capture thread failed to start: {}", e);
    }
}

fn capture_thread(sink: AudioSink, mono: bool) {
    let mut last_error: Option<String> = None;
    loop {
        while !sink.has_listeners() {
            std::thread::sleep(Duration::from_millis(200));
        }
        let (tx, rx) = mpsc::channel::<String>();
        match start_stream(sink.clone(), mono, tx) {
            Ok(capture) => {
                last_error = None;
                info!("audio capture: ScreenCaptureKit system audio ({} Hz, {} ch)", SAMPLE_RATE, CHANNELS);
                let stopped = wait_while_listened(&sink, &rx);
                drop(capture);
                match stopped {
                    None => info!("audio capture: stopped (no one listening)"),
                    Some(why) => {
                        warn!("audio capture stopped: {}; restarting", why);
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
            Err(e) => {
                if last_error.as_deref() != Some(&e) {
                    warn!("audio capture unavailable: {}", e);
                    last_error = Some(e);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

/// Wait until no one listens (`None`) or the stream stops by itself (`Some`).
fn wait_while_listened(sink: &AudioSink, stopped: &Receiver<String>) -> Option<String> {
    loop {
        match stopped.recv_timeout(Duration::from_millis(200)) {
            Ok(why) => return Some(why),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Some("the stream went away".into()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !sink.has_listeners() {
            return None;
        }
    }
}

/// Turns the stream's float samples into 16-bit packets for the sink. Lives
/// in the output object; only ScreenCaptureKit's serial queue calls it.
struct Packetizer {
    sink: AudioSink,
    mono: bool,
    /// Mixing for the current format: (rate, channels) it was made for.
    downmix: Option<(u32, u16, Downmix)>,
    out: Vec<u8>,
    frame: Vec<f32>,
    audible: bool,
    packet_ts: u64,
}

impl Packetizer {
    /// Add `frames` frames read by `sample(frame, channel)`.
    fn push(&mut self, rate: u32, channels: u16, frames: usize, sample: impl Fn(usize, usize) -> f32) {
        if !matches!(&self.downmix, Some((r, c, _)) if *r == rate && *c == channels) {
            let d = Downmix::new(channels, 0, self.mono);
            self.sink.set_format(AudioFormat { sample_rate: rate, channels: d.out_channels() });
            self.downmix = Some((rate, channels, d));
            self.out.clear();
            self.audible = false;
        }
        let Some((_, _, downmix)) = &self.downmix else { return };
        let out_frame_bytes = downmix.out_channels() as usize * 2;
        let packet_bytes = (rate * PACKET_MS / 1000) as usize * out_frame_bytes;
        self.frame.resize(channels as usize, 0.0);
        if self.out.is_empty() {
            self.packet_ts = crate::audio::now_us();
        }
        for f in 0..frames {
            for c in 0..channels as usize {
                self.frame[c] = sample(f, c);
            }
            if !self.audible && self.frame.iter().any(|s| s.abs() > 1.0 / 32768.0) {
                self.audible = true;
            }
            downmix.push_frame(&self.frame, &mut self.out);
        }
        while self.out.len() >= packet_bytes {
            let rest = self.out.split_off(packet_bytes);
            let packet = std::mem::replace(&mut self.out, rest);
            // Pure silence isn't sent: players fill gaps with silence anyway.
            if self.audible {
                self.sink.send(AudioPacket { ts_us: self.packet_ts, data: Arc::new(packet) });
            }
            self.packet_ts += PACKET_MS as u64 * 1000;
            self.audible = false;
        }
    }
}

struct OutputIvars {
    packets: Mutex<Packetizer>,
    stopped: Sender<String>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class does
    // not implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "CollabVNCAudioOutput"]
    #[ivars = OutputIvars]
    struct AudioOutput;

    unsafe impl NSObjectProtocol for AudioOutput {}

    unsafe impl SCStreamOutput for AudioOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            // The 2×2 picture ScreenCaptureKit insists on: ignored.
            if kind != SCStreamOutputType::Audio {
                return;
            }
            let mut p = self.ivars().packets.lock().unwrap();
            // SAFETY: the sample buffer is valid for the duration of the call.
            unsafe { read_audio(sample, &mut p) };
        }
    }

    unsafe impl SCStreamDelegate for AudioOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let _ = self.ivars().stopped.send(error.localizedDescription().to_string());
        }
    }
);

impl AudioOutput {
    fn new(packets: Packetizer, stopped: Sender<String>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { packets: Mutex::new(packets), stopped });
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// An AudioBufferList with room for several buffers: the same layout as
/// CoreAudio's variable-length struct, with a fixed maximum.
#[repr(C)]
struct BufferList {
    count: u32,
    buffers: [AudioBuffer; MAX_BUFFERS],
}

/// Read one audio sample buffer's float PCM into the packetizer.
unsafe fn read_audio(sample: &CMSampleBuffer, p: &mut Packetizer) {
    let Some(desc) = (unsafe { sample.format_description() }) else { return };
    let asbd = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&desc) };
    let Some(asbd) = (unsafe { asbd.as_ref() }) else { return };
    if asbd.mFormatID != kAudioFormatLinearPCM
        || asbd.mFormatFlags & kAudioFormatFlagIsFloat == 0
        || asbd.mBitsPerChannel != 32
        || asbd.mChannelsPerFrame == 0
    {
        return;
    }
    let channels = asbd.mChannelsPerFrame as usize;
    let rate = asbd.mSampleRate.round() as u32;
    let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
    let frames = unsafe { sample.num_samples() }.max(0) as usize;
    if frames == 0 || rate == 0 {
        return;
    }

    // SAFETY: BufferList is plain data; all-zero is a valid empty list.
    let mut list: BufferList = unsafe { std::mem::zeroed() };
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            &mut list as *mut BufferList as *mut AudioBufferList,
            std::mem::size_of::<BufferList>(),
            None,
            None,
            0,
            &mut block,
        )
    };
    // The block buffer keeps the samples alive; released when this drops.
    let _block = NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
    if status != 0 {
        return;
    }
    let n = (list.count as usize).min(MAX_BUFFERS);
    let bufs = &list.buffers[..n];
    // Each buffer as a float slice, checked against the frame count.
    let mut chans: Vec<&[f32]> = Vec::with_capacity(n);
    for b in bufs {
        if b.mData.is_null() {
            return;
        }
        let len = b.mDataByteSize as usize / 4;
        chans.push(unsafe { std::slice::from_raw_parts(b.mData as *const f32, len) });
    }
    if planar {
        // One buffer per channel.
        if chans.len() < channels || chans.iter().take(channels).any(|c| c.len() < frames) {
            return;
        }
        p.push(rate, channels as u16, frames, |f, c| chans[c][f]);
    } else {
        // One buffer, channels interleaved.
        let Some(data) = chans.first() else { return };
        if data.len() < frames * channels {
            return;
        }
        p.push(rate, channels as u16, frames, |f, c| data[f * channels + c]);
    }
}

/// The running audio stream. Stops capture when dropped.
struct Capture {
    stream: Retained<SCStream>,
    _output: Retained<AudioOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let stream = &self.stream;
        // SAFETY: the stream is live; stopping it reports through the handler.
        if let Some(e) = wait_completion(|h| unsafe { stream.stopCaptureWithCompletionHandler(Some(h)) }) {
            warn!("stopping the audio stream: {}", e);
        }
    }
}

fn start_stream(sink: AudioSink, mono: bool, stopped: Sender<String>) -> Result<Capture, String> {
    let displays = shareable_displays().map_err(|e| {
        format!(
            "ScreenCaptureKit won't share ({e}). Allow this app in System Settings → Privacy & \
             Security → Screen & System Audio Recording, then restart the server."
        )
    })?;
    // Audio is system-wide; the filter only needs some display to hang off.
    let display = displays.first().ok_or("no displays to attach the audio stream to")?;
    unsafe {
        let config = SCStreamConfiguration::new();
        // Audio needs macOS 13: on 12.x these setters don't exist.
        if !config.respondsToSelector(sel!(setCapturesAudio:)) {
            return Err("sharing sound needs macOS 13 or later".into());
        }
        config.setCapturesAudio(true);
        config.setSampleRate(SAMPLE_RATE as isize);
        config.setChannelCount(CHANNELS as isize);
        config.setExcludesCurrentProcessAudio(true);
        // The smallest picture ScreenCaptureKit allows, once a second.
        config.setWidth(2);
        config.setHeight(2);
        config.setMinimumFrameInterval(CMTime::new(1, 1));
        config.setQueueDepth(3);
        config.setShowsCursor(false);

        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            display,
            &NSArray::new(),
        );
        let packets = Packetizer {
            sink,
            mono,
            downmix: None,
            out: Vec::new(),
            frame: Vec::new(),
            audible: false,
            packet_ts: 0,
        };
        let output = AudioOutput::new(packets, stopped);
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            Some(ProtocolObject::from_ref(&*output)),
        );
        // Its own queue: nothing here waits on, or is waited on by, the
        // screen capture's queue.
        let queue = DispatchQueue::new("com.collabvnc.audio", DispatchQueueAttr::SERIAL);
        for kind in [SCStreamOutputType::Audio, SCStreamOutputType::Screen] {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), kind, Some(&queue))
                .map_err(|e| e.localizedDescription().to_string())?;
        }
        if let Some(e) = wait_completion(|h| stream.startCaptureWithCompletionHandler(Some(h))) {
            return Err(e);
        }
        Ok(Capture { stream, _output: output, _queue: queue })
    }
}
