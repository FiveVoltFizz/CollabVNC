//! Windows audio capture: WASAPI loopback of the default output device, i.e.
//! whatever the speakers or headphones are playing.
//!
//! Runs on its own thread ("audio-capture"), on the CPU, with nothing shared
//! with the GPU video pipeline in `pump`. It holds the device only while
//! someone is listening: with no listeners it releases it and checks back
//! every 200 ms, costing nothing. It follows the default device when that
//! changes (headphones plugged in) and reopens it after errors.
//!
//! The mix format (usually 32-bit float, 48 kHz) is kept at its own rate and
//! mixed down to stereo or mono 16-bit PCM in 20 ms packets. Packets of pure
//! silence aren't sent: a listener's player fills gaps with silence anyway.

use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use tracing::{info, warn};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

use crate::audio::{AudioFormat, AudioPacket, AudioSink, Downmix};

/// Length of one packet sent to listeners.
const PACKET_MS: u32 = 20;
/// How often the capture buffer is drained.
const POLL: Duration = Duration::from_millis(10);
/// How often to check whether the default output device changed.
const DEVICE_CHECK: Duration = Duration::from_secs(1);
/// WASAPI's buffer: generous, so a late poll never loses sound.
const BUFFER_100NS: i64 = 2_000_000; // 200 ms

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
    super::com_init();
    let mut last_error: Option<String> = None;
    loop {
        while !sink.has_listeners() {
            std::thread::sleep(Duration::from_millis(200));
        }
        match Loopback::open(mono) {
            Ok(mut lb) => {
                last_error = None;
                info!(
                    "audio capture: {} ({} Hz, {} ch → {} ch 16-bit PCM)",
                    lb.device_name, lb.rate, lb.in_channels, lb.downmix.out_channels()
                );
                sink.set_format(AudioFormat { sample_rate: lb.rate, channels: lb.downmix.out_channels() });
                match lb.run(&sink) {
                    Ok(Stop::NoListeners) => info!("audio capture: stopped (no one listening)"),
                    Ok(Stop::DeviceChanged) => info!("audio capture: the default output device changed"),
                    Err(e) => {
                        warn!("audio capture: {:#}; reopening", e);
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
            }
            Err(e) => {
                // Say it once, not every two seconds.
                let msg = format!("{:#}", e);
                if last_error.as_deref() != Some(&msg) {
                    warn!("audio capture unavailable: {}", msg);
                    last_error = Some(msg);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

enum Stop {
    NoListeners,
    DeviceChanged,
}

#[derive(Clone, Copy)]
enum SampleKind {
    F32,
    I16,
    /// Signed integer in a 24-bit container.
    I24,
    /// Signed integer in a 32-bit container (24 or 32 valid bits).
    I32,
}

struct Loopback {
    enumerator: IMMDeviceEnumerator,
    device_id: String,
    device_name: String,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    rate: u32,
    in_channels: u16,
    block_align: usize,
    kind: SampleKind,
    downmix: Downmix,
}

impl Loopback {
    fn open(mono: bool) -> Result<Self> {
        // SAFETY: plain COM calls on a thread with COM initialised; the mix
        // format pointer is read within its size and freed once.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("no audio device enumerator")?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("no default output device")?;
            let device_id = device_id(&device).unwrap_or_default();
            let device_name = friendly_name(&device).unwrap_or_else(|| "default output".into());
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("can't open the output device")?;
            let pwfx = client.GetMixFormat().context("no mix format")?;
            let parsed = parse_format(pwfx as *const u8);
            let init = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                BUFFER_100NS,
                0,
                pwfx as *const WAVEFORMATEX,
                None,
            );
            CoTaskMemFree(Some(pwfx as *const _));
            let (rate, in_channels, block_align, kind, mask) = parsed?;
            init.context("can't start loopback capture")?;
            let capture: IAudioCaptureClient = client.GetService().context("no capture service")?;
            client.Start().context("can't start capture")?;
            Ok(Self {
                enumerator,
                device_id,
                device_name,
                client,
                capture,
                rate,
                in_channels,
                block_align,
                kind,
                downmix: Downmix::new(in_channels, mask, mono),
            })
        }
    }

    fn run(&mut self, sink: &AudioSink) -> Result<Stop> {
        let out_frame_bytes = self.downmix.out_channels() as usize * 2;
        let packet_bytes = (self.rate * PACKET_MS / 1000) as usize * out_frame_bytes;
        let mut out: Vec<u8> = Vec::with_capacity(packet_bytes * 2);
        let mut frame = vec![0f32; self.in_channels as usize];
        // Whether anything audible went into the packet being built.
        let mut audible = false;
        let mut packet_ts = crate::audio::now_us();
        let mut last_device_check = Instant::now();

        loop {
            if !sink.has_listeners() {
                return Ok(Stop::NoListeners);
            }
            if last_device_check.elapsed() >= DEVICE_CHECK {
                last_device_check = Instant::now();
                // SAFETY: COM call on this thread's enumerator.
                let now = unsafe {
                    self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok().and_then(|d| device_id(&d))
                };
                if let Some(id) = now {
                    if id != self.device_id {
                        return Ok(Stop::DeviceChanged);
                    }
                }
            }

            // SAFETY: the buffer from GetBuffer is `frames * block_align`
            // bytes and is read only before ReleaseBuffer.
            unsafe {
                loop {
                    let n = self.capture.GetNextPacketSize().context("capture failed")?;
                    if n == 0 {
                        break;
                    }
                    let mut data: *mut u8 = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    self.capture
                        .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                        .context("capture read failed")?;
                    let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null();
                    if out.is_empty() {
                        packet_ts = crate::audio::now_us();
                    }
                    if silent {
                        out.resize(out.len() + frames as usize * out_frame_bytes, 0);
                    } else {
                        let bytes = std::slice::from_raw_parts(data, frames as usize * self.block_align);
                        for f in bytes.chunks_exact(self.block_align) {
                            read_frame(f, self.kind, &mut frame);
                            if !audible && frame.iter().any(|s| s.abs() > 1.0 / 32768.0) {
                                audible = true;
                            }
                            self.downmix.push_frame(&frame, &mut out);
                        }
                    }
                    self.capture.ReleaseBuffer(frames).context("capture release failed")?;

                    while out.len() >= packet_bytes {
                        let rest = out.split_off(packet_bytes);
                        let packet = std::mem::replace(&mut out, rest);
                        if audible {
                            sink.send(AudioPacket { ts_us: packet_ts, data: std::sync::Arc::new(packet) });
                        }
                        packet_ts += PACKET_MS as u64 * 1000;
                        audible = false;
                    }
                }
            }
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        // SAFETY: stopping a started client; errors don't matter here.
        let _ = unsafe { self.client.Stop() };
    }
}

/// (rate, channels, block align, sample kind, channel mask) from a
/// WAVEFORMATEX or WAVEFORMATEXTENSIBLE. Read field by field: the structs are
/// byte-packed.
unsafe fn parse_format(p: *const u8) -> Result<(u32, u16, usize, SampleKind, u32)> {
    let u16_at = |o: usize| std::ptr::read_unaligned(p.add(o) as *const u16);
    let u32_at = |o: usize| std::ptr::read_unaligned(p.add(o) as *const u32);
    let tag = u16_at(0);
    let channels = u16_at(2);
    let rate = u32_at(4);
    let block_align = u16_at(12) as usize;
    let bits = u16_at(14);
    let cb_size = u16_at(16);
    const PCM: u32 = 1;
    const FLOAT: u32 = 3;
    const EXTENSIBLE: u16 = 0xFFFE;
    let (format, mask) = if tag == EXTENSIBLE && cb_size >= 22 {
        // SubFormat's first field is the plain format tag.
        (u32_at(24), u32_at(20))
    } else {
        (tag as u32, 0)
    };
    let kind = match (format, bits) {
        (FLOAT, 32) => SampleKind::F32,
        (PCM, 16) => SampleKind::I16,
        (PCM, 24) => SampleKind::I24,
        (PCM, 32) => SampleKind::I32,
        _ => return Err(anyhow!("unsupported mix format (tag {:#x}, {} bits)", format, bits)),
    };
    if channels == 0 || rate == 0 || block_align < channels as usize * (bits as usize / 8) {
        return Err(anyhow!("odd mix format ({} ch, {} Hz, block {})", channels, rate, block_align));
    }
    Ok((rate, channels, block_align, kind, mask))
}

fn read_frame(f: &[u8], kind: SampleKind, out: &mut [f32]) {
    for (i, s) in out.iter_mut().enumerate() {
        *s = match kind {
            SampleKind::F32 => f32::from_le_bytes([f[i * 4], f[i * 4 + 1], f[i * 4 + 2], f[i * 4 + 3]]),
            SampleKind::I16 => i16::from_le_bytes([f[i * 2], f[i * 2 + 1]]) as f32 / 32768.0,
            SampleKind::I24 => {
                let v = i32::from_le_bytes([0, f[i * 3], f[i * 3 + 1], f[i * 3 + 2]]);
                v as f32 / 2_147_483_648.0
            }
            SampleKind::I32 => {
                i32::from_le_bytes([f[i * 4], f[i * 4 + 1], f[i * 4 + 2], f[i * 4 + 3]]) as f32 / 2_147_483_648.0
            }
        };
    }
}

fn device_id(device: &IMMDevice) -> Option<String> {
    // SAFETY: GetId hands back a COM-allocated string, freed here.
    unsafe {
        let p = device.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// The device's name as Windows shows it, e.g. "Speakers (Realtek Audio)".
fn friendly_name(device: &IMMDevice) -> Option<String> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::STGM_READ;
    // SAFETY: reading one property from the device's store.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let v = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let s = v.to_string();
        if s.is_empty() { None } else { Some(s) }
    }
}
