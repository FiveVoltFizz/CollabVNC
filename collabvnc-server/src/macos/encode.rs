//! VideoToolbox H.264 encoding on the media engine.
//!
//! Frames come in as the pixel buffers ScreenCaptureKit (or the Metal
//! compositor) produced: BGRA, IOSurface-backed, GPU-resident. VideoToolbox
//! converts BGRA to YUV and encodes, both in hardware — nothing is read back
//! to the CPU and there is no software colour conversion.
//!
//! Output is rewritten from VideoToolbox's AVCC framing (length-prefixed NAL
//! units, parameter sets kept out of band in the format description) into the
//! Annex-B stream the clients' WebCodecs decoders take: start codes, with the
//! SPS and PPS repeated in front of every keyframe so a decoder can join at any
//! keyframe.

use std::ffi::{c_int, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{bail, Result};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, kCMVideoCodecType_H264, CMSampleBuffer,
    CMTime, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
};
use objc2_core_video::CVPixelBuffer;
use objc2_video_toolbox::{
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxFrameDelayCount,
    kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime,
    kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
    kVTEncodeFrameOptionKey_ForceKeyFrame, kVTProfileLevel_H264_Baseline_AutoLevel,
    kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel,
    kVTProfileLevel_H264_ConstrainedHigh_AutoLevel,
    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder, VTCompressionSession,
    VTEncodeInfoFlags, VTSessionCopyProperty, VTSessionSetProperty,
};
use tracing::{info, warn};

use crate::h264::{avcc_to_annexb, codec_string, START_CODE};
use crate::video::{auto_kbps, VideoChunk, VideoSink};

/// What the encoder turned out to be — for the log and the self-test.
#[derive(Clone, Debug)]
pub struct EncoderInfo {
    pub hardware: bool,
    pub low_latency: bool,
    pub profile: &'static str,
    pub width: u32,
    pub height: u32,
    pub kbps: u32,
}

/// The most recently created encoder's configuration.
static LAST_INFO: Mutex<Option<EncoderInfo>> = Mutex::new(None);

pub fn last_info() -> Option<EncoderInfo> {
    LAST_INFO.lock().ok().and_then(|g| g.clone())
}

/// What the output callback needs. Owned by the encoder, borrowed by
/// VideoToolbox's callback thread through the raw pointer it was handed.
struct Ctx {
    sink: VideoSink,
}

pub struct HwEncoder {
    session: CFRetained<VTCompressionSession>,
    ctx: *const Ctx,
    force_key: CFRetained<CFDictionary>,
    start: Instant,
    last_pts: i64,
    pub info: EncoderInfo,
}

// SAFETY: a compression session is safe to use from any one thread at a time,
// which `&mut self` on `encode` guarantees; `ctx` is only ever read, by
// VideoToolbox's callback, through a shared reference.
unsafe impl Send for HwEncoder {}

impl HwEncoder {
    pub fn new(width: u32, height: u32, fps: u32, kbps: u32, sink: VideoSink) -> Result<Self> {
        let kbps = if kbps > 0 { kbps } else { auto_kbps(width, height, fps) };
        let ctx = Arc::into_raw(Arc::new(Ctx { sink }));

        // Ask for the hardware encoder with low-latency rate control, and back
        // off one requirement at a time rather than failing outright. The last
        // attempt lets VideoToolbox use a software encoder if it must.
        let attempts: [(bool, bool); 3] = [(true, true), (true, false), (false, false)];
        let mut made = None;
        for (require_hw, low_latency) in attempts {
            match unsafe { create_session(width, height, require_hw, low_latency, ctx) } {
                Some(s) => {
                    made = Some((s, require_hw, low_latency));
                    break;
                }
                None => continue,
            }
        }
        let Some((session, required_hw, low_latency)) = made else {
            // SAFETY: no session holds the context, so this is the only owner.
            unsafe { drop(Arc::from_raw(ctx)) };
            bail!(
                "VideoToolbox could not create an H.264 encoder for {}x{} — the size may exceed \
                 what the hardware encoder supports",
                width,
                height
            );
        };

        // Real-time, no B-frames (they add a frame of latency and reorder
        // output), and a keyframe at least every two seconds so a viewer that
        // joins mid-stream is never kept waiting long.
        let profile = unsafe {
            set(&session, kVTCompressionPropertyKey_RealTime, CFBoolean::new(true));
            set(&session, kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false));
            set(&session, kVTCompressionPropertyKey_AverageBitRate, &CFNumber::new_i64(kbps as i64 * 1000));
            set(&session, kVTCompressionPropertyKey_ExpectedFrameRate, &CFNumber::new_f64(fps as f64));
            set(&session, kVTCompressionPropertyKey_MaxKeyFrameInterval, &CFNumber::new_i32(fps.max(1) as i32 * 2));
            set(&session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, &CFNumber::new_f64(2.0));
            // Hand each frame back as soon as it's encoded, never holding one
            // to look ahead, and spend the media engine's time on speed: a
            // remote desktop wants the frame now more than a few percent
            // fewer bits. Either may be refused on older systems; that's fine.
            set(&session, kVTCompressionPropertyKey_MaxFrameDelayCount, &CFNumber::new_i32(0));
            set(&session, kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, CFBoolean::new(true));
            // Low-latency rate control only accepts the constrained profiles.
            // Constrained High compresses best; Baseline is the oldest fallback.
            let profiles: [(&CFString, &'static str); 3] = [
                (kVTProfileLevel_H264_ConstrainedHigh_AutoLevel, "Constrained High"),
                (kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel, "Constrained Baseline"),
                (kVTProfileLevel_H264_Baseline_AutoLevel, "Baseline"),
            ];
            profiles
                .iter()
                .find(|(p, _)| set(&session, kVTCompressionPropertyKey_ProfileLevel, *p))
                .map(|(_, name)| *name)
                .unwrap_or("encoder default")
        };
        unsafe { session.prepare_to_encode_frames() };

        // A session made under RequireHardwareAcceleratedVideoEncoder is
        // hardware by definition: VideoToolbox refuses to create it otherwise.
        // Ask only when it wasn't required, because with low-latency rate
        // control UsingHardwareAcceleratedVideoEncoder reads false even on
        // Apple silicon's media engine.
        let hardware = required_hw || unsafe { using_hardware(&session) };
        let info = EncoderInfo { hardware, low_latency, profile, width, height, kbps };
        info!(
            "VideoToolbox H.264 {}x{}: {} encoder{}, {}, {} kbit/s",
            width,
            height,
            if hardware { "hardware" } else { "SOFTWARE" },
            if low_latency { ", low-latency rate control" } else { "" },
            profile,
            kbps
        );
        if !hardware {
            warn!("no hardware H.264 encoder took this stream — encoding on the CPU");
        }
        if let Ok(mut g) = LAST_INFO.lock() {
            *g = Some(info.clone());
        }

        let force_key = CFDictionary::<CFString, CFBoolean>::from_slices(
            &[unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }],
            &[CFBoolean::new(true)],
        );
        // SAFETY: only the key/value types are erased; the dictionary is as built.
        let force_key: CFRetained<CFDictionary> = unsafe { CFRetained::cast_unchecked(force_key) };

        Ok(Self { session, ctx, force_key, start: Instant::now(), last_pts: -1, info })
    }

    /// Submit one frame. Returns as soon as VideoToolbox has queued it; the
    /// encoded access unit arrives on the sink from VideoToolbox's own thread.
    pub fn encode(&mut self, frame: &CVPixelBuffer, force_key: bool) -> Result<()> {
        // Timestamps must strictly increase; two submissions inside the same
        // microsecond (a capture frame and a keyframe re-send) must not tie.
        let now = self.start.elapsed().as_micros() as i64;
        self.last_pts = now.max(self.last_pts + 1);
        let pts = unsafe { CMTime::new(self.last_pts, 1_000_000) };
        let props = if force_key { Some(&*self.force_key) } else { None };
        // SAFETY: `frame` is a live pixel buffer; VideoToolbox retains it for as
        // long as it needs it.
        let status = unsafe {
            self.session.encode_frame(
                frame,
                pts,
                kCMTimeInvalid,
                props,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status != 0 {
            bail!("VTCompressionSessionEncodeFrame failed (OSStatus {})", status);
        }
        Ok(())
    }
}

impl Drop for HwEncoder {
    fn drop(&mut self) {
        unsafe {
            // Flush and tear down before freeing the context, so no callback
            // can run against it afterwards.
            self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
            drop(Arc::from_raw(self.ctx));
        }
    }
}

/// One attempt at creating the session with the given encoder requirements.
unsafe fn create_session(
    width: u32,
    height: u32,
    require_hw: bool,
    low_latency: bool,
    ctx: *const Ctx,
) -> Option<CFRetained<VTCompressionSession>> {
    let mut keys: Vec<&CFString> = Vec::new();
    if require_hw {
        keys.push(unsafe { kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder });
    }
    if low_latency {
        keys.push(unsafe { kVTVideoEncoderSpecification_EnableLowLatencyRateControl });
    }
    let values: Vec<&CFBoolean> = keys.iter().map(|_| CFBoolean::new(true)).collect();
    let spec = (!keys.is_empty()).then(|| CFDictionary::<CFString, CFBoolean>::from_slices(&keys, &values));

    let mut raw: *mut VTCompressionSession = ptr::null_mut();
    let status = unsafe {
        VTCompressionSession::create(
            None,
            width as i32,
            height as i32,
            kCMVideoCodecType_H264,
            spec.as_deref().map(|d| d.as_opaque()),
            None,
            None,
            Some(on_encoded),
            ctx as *mut c_void,
            NonNull::from(&mut raw),
        )
    };
    match NonNull::new(raw) {
        // SAFETY: a successful create hands back a +1 reference.
        Some(p) if status == 0 => Some(unsafe { CFRetained::from_raw(p) }),
        _ => None,
    }
}

/// Set one session property; returns whether VideoToolbox accepted it.
unsafe fn set(session: &VTCompressionSession, key: &CFString, value: &CFType) -> bool {
    unsafe { VTSessionSetProperty(session, key, Some(value)) == 0 }
}

/// Whether VideoToolbox actually picked a hardware encoder.
unsafe fn using_hardware(session: &VTCompressionSession) -> bool {
    let mut out: *const CFType = ptr::null();
    let status = unsafe {
        VTSessionCopyProperty(
            session,
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
            None,
            (&mut out as *mut *const CFType).cast(),
        )
    };
    let Some(p) = NonNull::new(out as *mut CFType) else { return false };
    // SAFETY: a "Copy" getter returns a +1 reference.
    let value = unsafe { CFRetained::from_raw(p) };
    status == 0 && value.downcast_ref::<CFBoolean>().map(|b| b.as_bool()).unwrap_or(false)
}

/// VideoToolbox's output callback, on its own thread.
unsafe extern "C-unwind" fn on_encoded(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // Never let a panic unwind into VideoToolbox.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if status != 0 || sample.is_null() || flags.contains(VTEncodeInfoFlags::FrameDropped) {
            return;
        }
        // SAFETY: `refcon` is the context the session was created with; the
        // encoder frees it only after invalidating the session.
        let ctx = unsafe { &*(refcon as *const Ctx) };
        if let Some(chunk) = unsafe { to_annexb(&*sample) } {
            ctx.sink.send(chunk);
        }
    }));
}

/// Whether the sample is a sync (key) frame. VideoToolbox marks the others
/// with `NotSync`; a sample with no attachments at all is a sync sample.
unsafe fn is_keyframe(sample: &CMSampleBuffer) -> bool {
    let Some(array) = (unsafe { sample.sample_attachments_array(false) }) else { return true };
    if array.count() < 1 {
        return true;
    }
    let first = unsafe { array.value_at_index(0) } as *const CFDictionary;
    if first.is_null() {
        return true;
    }
    // SAFETY: sample attachments are CFString-keyed dictionaries.
    let attachments: &CFDictionary<CFString, CFType> = unsafe { (*first).cast_unchecked() };
    match attachments.get(unsafe { kCMSampleAttachmentKey_NotSync }) {
        Some(v) => !v.downcast_ref::<CFBoolean>().map(|b| b.as_bool()).unwrap_or(false),
        None => true,
    }
}

/// Rewrite one encoded sample as an Annex-B access unit.
unsafe fn to_annexb(sample: &CMSampleBuffer) -> Option<VideoChunk> {
    let keyframe = unsafe { is_keyframe(sample) };
    let format = unsafe { sample.format_description() }?;
    let mut out = Vec::new();
    let mut codec = None;

    // Parameter-set count and the size of each NAL length prefix (normally 4).
    let mut count = 0usize;
    let mut prefix: c_int = 4;
    unsafe {
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            &format,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut count,
            &mut prefix,
        );
    }
    if keyframe {
        for i in 0..count {
            let mut p: *const u8 = ptr::null();
            let mut size = 0usize;
            let status = unsafe {
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    &format,
                    i,
                    &mut p,
                    &mut size,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status != 0 || p.is_null() {
                break;
            }
            let set = unsafe { std::slice::from_raw_parts(p, size) };
            // The SPS (first set) carries profile, constraints and level: the
            // three bytes of an `avc1.PPCCLL` codec string.
            if i == 0 {
                codec = codec_string(set).map(Arc::from);
            }
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(set);
        }
    }

    // The encoded NAL units. A block buffer can be non-contiguous, so copy it
    // out rather than reading through a pointer into it.
    let block = unsafe { sample.data_buffer() }?;
    let len = unsafe { block.data_length() };
    let mut avcc = vec![0u8; len];
    let dst = NonNull::new(avcc.as_mut_ptr().cast::<c_void>())?;
    if unsafe { block.copy_data_bytes(0, len, dst) } != 0 {
        return None;
    }
    avcc_to_annexb(&avcc, prefix.max(0) as usize, &mut out);

    (!out.is_empty()).then(|| VideoChunk { keyframe, codec, data: Arc::new(out) })
}
