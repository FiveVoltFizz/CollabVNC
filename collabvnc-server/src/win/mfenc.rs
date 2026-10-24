//! Media Foundation H.264: the GPU vendor's hardware encoder through one API.
//!
//! Encoders are tried in order: hardware encoders on the adapter that drives
//! the displays (NVENC, AMD VCN, Intel Quick Sync — whatever the driver
//! registered), then Microsoft's software encoder. The first that accepts the
//! stream wins, and the log and self-test say which it was.
//!
//! Input is NV12 D3D11 textures, handed over without a copy. Hardware encoders
//! are asynchronous: they say when they want input and when output is ready.
//! A thread waits on those events; the capture thread hands frames straight to
//! the encoder when it's waiting for one, or leaves the newest in a slot for it
//! — so a busy encoder drops stale frames rather than queueing them.
//!
//! Output is Annex-B already. Keyframes are checked for an SPS and PPS, and
//! given them from the media type if the encoder left them out, so a viewer
//! can start at any keyframe.

use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use tracing::{info, warn};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

use super::gpu::Gpu;
use super::{com_init, Mt};
use crate::h264::{codec_string, nal_type, nal_units};
use crate::video::{VideoChunk, VideoSink};

/// What the encoder turned out to be — for the log and the self-test.
#[derive(Clone, Debug)]
pub struct EncoderInfo {
    pub name: String,
    pub hardware: bool,
    /// Reads the GPU textures directly (rather than through a CPU copy).
    pub d3d: bool,
    pub low_latency: bool,
    pub rate_control: &'static str,
    pub profile: &'static str,
    pub width: u32,
    pub height: u32,
    pub kbps: u32,
}

static LAST_INFO: Mutex<Option<EncoderInfo>> = Mutex::new(None);

pub fn last_info() -> Option<EncoderInfo> {
    LAST_INFO.lock().ok().and_then(|g| g.clone())
}

fn startup() -> Result<()> {
    static STARTED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    STARTED
        .get_or_init(|| {
            com_init();
            // SAFETY: plain initialisation, once per process.
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| e.to_string())
        })
        .clone()
        .map_err(|e| anyhow::anyhow!("Media Foundation won't start: {e}"))
}

struct Candidate {
    act: IMFActivate,
    name: String,
    hardware: bool,
}

fn friendly_name(act: &IMFActivate) -> String {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: on success `p` is a CoTaskMem string we free here.
    unsafe {
        if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len).is_ok() && !p.is_null() {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            return s;
        }
    }
    "(unnamed encoder)".into()
}

/// Take ownership of an MFTEnum array.
unsafe fn take_activates(pp: *mut Option<IMFActivate>, n: u32) -> Vec<IMFActivate> {
    if pp.is_null() {
        return Vec::new();
    }
    let v = std::slice::from_raw_parts_mut(pp, n as usize).iter_mut().filter_map(|a| a.take()).collect();
    CoTaskMemFree(Some(pp as *const _));
    v
}

/// Hardware H.264 encoders on the adapter `luid`, then the software ones.
fn candidates(luid: LUID) -> Vec<Candidate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut out = Vec::new();
    // For a driver whose hardware encoder misbehaves, and for testing the
    // fallback: skip straight to the software encoders.
    let hardware = std::env::var_os("COLLABVNC_SOFTWARE_ENCODER").is_none();
    // SAFETY: out-pointers valid for each call; arrays freed by take_activates.
    unsafe {
        let hw_flags = MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
        let mut pp: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        // MFTEnum2 can filter by adapter, so a hybrid-GPU laptop gets the
        // encoder on the GPU that owns the textures.
        let mut attrs = None;
        let by_adapter = !hardware
            || MFCreateAttributes(&mut attrs, 1).is_ok()
            && attrs.as_ref().is_some_and(|a| {
                let bytes = std::slice::from_raw_parts(
                    (&luid as *const LUID).cast::<u8>(),
                    std::mem::size_of::<LUID>(),
                );
                a.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes).is_ok()
            })
            && MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, hw_flags, Some(&input), Some(&output), attrs.as_ref(), &mut pp, &mut n)
                .is_ok();
        if hardware && !by_adapter {
            pp = std::ptr::null_mut();
            n = 0;
            let _ = MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, hw_flags, Some(&input), Some(&output), &mut pp, &mut n);
        }
        for act in take_activates(pp, n) {
            out.push(Candidate { name: friendly_name(&act), act, hardware: true });
        }
        let sw_flags = MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
        let mut pp: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        let _ = MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, sw_flags, Some(&input), Some(&output), &mut pp, &mut n);
        for act in take_activates(pp, n) {
            out.push(Candidate { name: friendly_name(&act), act, hardware: false });
        }
    }
    out
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// The video attributes both media types share.
unsafe fn video_type(subtype: &GUID, width: u32, height: u32, fps: u32) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
    t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps.max(1), 1))?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    // What the NV12 conversion produced, so the stream can say so.
    t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
    t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
    t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
    Ok(t)
}

/// What both the capture thread and the event thread use, behind one lock.
struct Core {
    mft: IMFTransform,
    codec: Option<ICodecAPI>,
    provides_samples: bool,
    out_size: u32,
    sink: VideoSink,
    /// SPS + PPS from the output type, for keyframes that arrive without.
    seq_header: Vec<u8>,
    codec_str: Option<Arc<str>>,
}

struct State {
    core: Core,
    /// The encoder asked for this many frames that we didn't have yet.
    need: u32,
    /// The newest frame not yet taken, and whether it must be a keyframe.
    pending: Option<(IMFSample, bool)>,
    stopping: bool,
}

type Shared = Arc<Mt<Mutex<State>>>;

impl Core {
    fn read_seq_header(&mut self) {
        // SAFETY: plain attribute reads on a live media type.
        unsafe {
            let Ok(t) = self.mft.GetOutputCurrentType(0) else { return };
            let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else { return };
            let mut buf = vec![0u8; n as usize];
            if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None).is_ok() {
                self.seq_header = buf;
            }
        }
    }

    fn submit(&self, sample: &IMFSample, key: bool) -> windows::core::Result<()> {
        // SAFETY: plain calls on live objects.
        unsafe {
            if key {
                if let Some(c) = &self.codec {
                    let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
            self.mft.ProcessInput(0, sample, 0)
        }
    }

    /// Take one output if there is one. `Ok(false)`: the encoder needs more input.
    fn pull(&mut self) -> Result<bool> {
        // SAFETY: the output buffer struct is filled and emptied per the
        // ProcessOutput contract: we own whatever sample and events it returns.
        unsafe {
            let sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                Some(s)
            };
            let mut bufs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut bufs, &mut status);
            let sample = ManuallyDrop::take(&mut bufs[0].pSample);
            drop(ManuallyDrop::take(&mut bufs[0].pEvents));
            match r {
                Ok(()) => {
                    if let Some(s) = sample {
                        self.emit(&s)?;
                    }
                    Ok(true)
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder changed its output format; take what it offers.
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.read_seq_header();
                    Ok(true)
                }
                Err(e) => Err(e).context("encoder output"),
            }
        }
    }

    fn emit(&mut self, sample: &IMFSample) -> Result<()> {
        // SAFETY: the buffer is locked for exactly as long as it's read.
        let mut data = unsafe {
            let buf = sample.ConvertToContiguousBuffer()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut p, None, Some(&mut len))?;
            let v = std::slice::from_raw_parts(p, len as usize).to_vec();
            let _ = buf.Unlock();
            v
        };
        if data.is_empty() {
            return Ok(());
        }
        let clean = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0) != 0;
        let (has_idr, has_sps) = nal_units(&data).iter().fold((false, false), |(i, s), n| {
            (i || nal_type(n) == 5, s || nal_type(n) == 7)
        });
        let keyframe = clean || has_idr;
        if keyframe && !has_sps && !self.seq_header.is_empty() {
            let mut v = self.seq_header.clone();
            v.extend_from_slice(&data);
            data = v;
        }
        if keyframe {
            if let Some(sps) = nal_units(&data).into_iter().find(|n| nal_type(n) == 7) {
                self.codec_str = codec_string(sps).map(Arc::from);
            }
        }
        self.sink.send(VideoChunk {
            keyframe,
            codec: if keyframe { self.codec_str.clone() } else { None },
            data: Arc::new(data),
        });
        Ok(())
    }
}

pub struct MfEncoder {
    shared: Shared,
    is_async: bool,
    act: IMFActivate,
    thread: Option<std::thread::JoinHandle<()>>,
    start: Instant,
    duration: i64,
    _manager: IMFDXGIDeviceManager,
    pub info: EncoderInfo,
}

impl MfEncoder {
    pub fn new(gpu: &Gpu, width: u32, height: u32, fps: u32, kbps: u32, sink: VideoSink) -> Result<Self> {
        startup()?;
        let kbps = if kbps > 0 { kbps } else { crate::video::auto_kbps(width, height, fps) };
        let mut token = 0u32;
        let mut manager = None;
        // SAFETY: out-pointers valid; the device is live.
        let manager = unsafe {
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let m = manager.context("no DXGI device manager")?;
            m.ResetDevice(&gpu.device, token)?;
            m
        };
        let mut errors = Vec::new();
        for c in candidates(gpu.luid) {
            match Self::open(&c, &manager, width, height, fps, kbps, sink.clone()) {
                Ok(enc) => {
                    info!(
                        "H.264 encoder: {} ({}{}), {}x{}, {} kbit/s, {}, profile {}",
                        enc.info.name,
                        if enc.info.hardware { "hardware" } else { "SOFTWARE" },
                        if enc.info.d3d { ", reads GPU textures directly" } else { ", via a CPU copy" },
                        width,
                        height,
                        kbps,
                        enc.info.rate_control,
                        enc.info.profile,
                    );
                    *LAST_INFO.lock().unwrap() = Some(enc.info.clone());
                    return Ok(enc);
                }
                Err(e) => {
                    // SAFETY: releases what ActivateObject created, if anything.
                    let _ = unsafe { c.act.ShutdownObject() };
                    errors.push(format!("{}: {e:#}", c.name));
                }
            }
        }
        if errors.is_empty() {
            bail!("no H.264 encoder is installed");
        }
        bail!("no H.264 encoder accepted {width}x{height}: {}", errors.join("; "))
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        c: &Candidate,
        manager: &IMFDXGIDeviceManager,
        width: u32,
        height: u32,
        fps: u32,
        kbps: u32,
        sink: VideoSink,
    ) -> Result<Self> {
        // SAFETY: the standard MFT setup sequence, on objects we own.
        unsafe {
            let mft: IMFTransform = c.act.ActivateObject().context("activate")?;
            let attrs = mft.GetAttributes().ok();
            let is_async = attrs.as_ref().is_some_and(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0);
            if is_async {
                attrs
                    .as_ref()
                    .context("async encoder without attributes")?
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .context("unlock async encoder")?;
            }
            let d3d_aware = attrs.as_ref().is_some_and(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0);
            if d3d_aware {
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                    .context("hand the encoder our GPU")?;
            } else if c.hardware {
                bail!("hardware encoder that can't take GPU textures");
            }
            if let Some(a) = &attrs {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            // Encoder settings. Some encoders only take these before the media
            // types are set; none of them is essential.
            let codec: Option<ICodecAPI> = mft.cast().ok();
            let set = |key: &GUID, v: VARIANT| codec.as_ref().is_some_and(|c| c.SetValue(key, &v).is_ok());
            let rate_control = if set(
                &CODECAPI_AVEncCommonRateControlMode,
                VARIANT::from(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32),
            ) {
                "low-delay VBR"
            } else if set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32)) {
                "CBR"
            } else {
                "encoder default"
            };
            set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(kbps * 1000));
            let low_latency = set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps.max(1) * 2));
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));

            // Output type first, as the encoders require. High profile without
            // B-frames: CABAC's savings, nothing reordered.
            let mut profile = None;
            let mut last_err = None;
            for (p, name) in [
                (eAVEncH264VProfile_High.0, "High"),
                (eAVEncH264VProfile_Main.0, "Main"),
                (eAVEncH264VProfile_Base.0, "Baseline"),
            ] {
                let t = video_type(&MFVideoFormat_H264, width, height, fps)?;
                t.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000)?;
                t.SetUINT32(&MF_MT_MPEG2_PROFILE, p as u32)?;
                match mft.SetOutputType(0, &t, 0) {
                    Ok(()) => {
                        profile = Some(name);
                        break;
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            let Some(profile) = profile else {
                return Err(last_err.unwrap()).context("output type");
            };
            let t = video_type(&MFVideoFormat_NV12, width, height, fps)?;
            mft.SetInputType(0, &t, 0).context("NV12 input")?;

            let si = mft.GetOutputStreamInfo(0).context("output stream info")?;
            let provides_samples = si.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            let mut core = Core {
                mft: mft.clone(),
                codec,
                provides_samples,
                out_size: si.cbSize.max(width * height),
                sink,
                seq_header: Vec::new(),
                codec_str: None,
            };
            core.read_seq_header();

            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).context("begin streaming")?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).context("start of stream")?;

            let shared: Shared = Arc::new(Mt(Mutex::new(State { core, need: 0, pending: None, stopping: false })));
            let thread = if is_async {
                let generator: IMFMediaEventGenerator = mft.cast().context("async encoder without events")?;
                let (s, g) = (shared.clone(), Mt(generator));
                Some(
                    std::thread::Builder::new()
                        .name("mf-encoder".into())
                        .spawn(move || events(s, g))
                        .context("encoder event thread")?,
                )
            } else {
                None
            };
            Ok(Self {
                shared,
                is_async,
                act: c.act.clone(),
                thread,
                start: Instant::now(),
                duration: 10_000_000 / fps.max(1) as i64,
                _manager: manager.clone(),
                info: EncoderInfo {
                    name: c.name.clone(),
                    hardware: c.hardware,
                    d3d: d3d_aware,
                    low_latency,
                    rate_control,
                    profile,
                    width,
                    height,
                    kbps,
                },
            })
        }
    }

    /// Encode one NV12 frame. Returns immediately: output goes to the sink.
    pub fn encode(&mut self, tex: &ID3D11Texture2D, force_key: bool) -> Result<()> {
        // SAFETY: wraps a live texture in an MF sample.
        let sample = unsafe {
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                if let Ok(len) = b2.GetContiguousLength() {
                    buf.SetCurrentLength(len)?;
                }
            }
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(self.start.elapsed().as_nanos() as i64 / 100)?;
            s.SetSampleDuration(self.duration)?;
            s
        };
        let mut st = self.shared.lock().unwrap();
        if self.is_async {
            if st.need > 0 {
                st.need -= 1;
                st.core.submit(&sample, force_key).context("encoder input")?;
            } else {
                // Latest wins — but a keyframe request survives replacement.
                let key = force_key || st.pending.as_ref().is_some_and(|p| p.1);
                st.pending = Some((sample, key));
            }
        } else {
            let mut r = st.core.submit(&sample, force_key);
            if r.as_ref().is_err_and(|e| e.code() == MF_E_NOTACCEPTING) {
                while st.core.pull()? {}
                r = st.core.submit(&sample, force_key);
            }
            r.context("encoder input")?;
            while st.core.pull()? {}
        }
        Ok(())
    }
}

/// An async encoder's event loop: feed it when it asks, collect what it makes.
fn events(shared: Shared, generator: Mt<IMFMediaEventGenerator>) {
    com_init();
    loop {
        // SAFETY: blocking wait on a live generator; fails once shut down.
        let Ok(ev) = (unsafe { generator.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) }) else { break };
        let kind = unsafe { ev.GetType() }.unwrap_or(0) as i32;
        let mut st = shared.lock().unwrap();
        if st.stopping {
            break;
        }
        let kind = MF_EVENT_TYPE(kind);
        if kind == METransformNeedInput {
            match st.pending.take() {
                Some((s, key)) => {
                    if let Err(e) = st.core.submit(&s, key) {
                        warn!("encoder input: {e}");
                    }
                }
                None => st.need += 1,
            }
        } else if kind == METransformHaveOutput {
            if let Err(e) = st.core.pull() {
                warn!("{e:#}");
            }
        } else if kind == METransformDrainComplete {
            break;
        }
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        let mft = {
            let mut st = self.shared.lock().unwrap();
            st.stopping = true;
            st.pending = None;
            st.core.mft.clone()
        };
        // SAFETY: shutting down objects we own; the event thread sees the
        // shutdown as a failed GetEvent and exits.
        unsafe {
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            match mft.cast::<IMFShutdown>() {
                Ok(s) => {
                    let _ = s.Shutdown();
                    if let Some(t) = self.thread.take() {
                        let _ = t.join();
                    }
                }
                // No IMFShutdown: drain, and let the thread finish on its own.
                Err(_) => {
                    let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
                }
            }
            let _ = self.act.ShutdownObject();
        }
    }
}
