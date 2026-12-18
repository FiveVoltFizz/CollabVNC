//! Audio streaming: the computer's sound, on its own WebSocket.
//!
//! Deliberately separate from everything that carries pixels. It has its own
//! listener (default :5903), its own broadcast channel and its own capture
//! thread, and shares no lock, queue or thread with VNC, the browser tiles or
//! the H.264 video stream, so a busy audio listener can never delay a frame.
//! Nothing runs without `--audio`, and capture stops while no one listens.
//!
//! Capture feeds an [`AudioSink`]:
//!   * Windows: WASAPI loopback of the default output device (`win::audio`).
//!   * elsewhere: not yet.
//!
//! Wire protocol (per WebSocket connection):
//!   1. With a server password, the client's first message is the ticket its
//!      login gave it: `{"type":"auth","ticket":"..."}` (as for video).
//!   2. TEXT `{"type":"config","codec":"pcm_s16le","sampleRate":48000,"channels":2}`,
//!      sent once the format is known, and again if it changes (another
//!      output device, say). Clients rebuild their player when it does.
//!   3. BINARY `[u64 capture time in µs, little-endian][interleaved samples]`.
//!      Every packet stands alone: a listener can join at any moment, and one
//!      that falls behind just loses the oldest packets. Nothing waits on a
//!      keyframe and nothing is asked of the capture side.
//!   4. Client → server `{"type":"pause"}` / `{"type":"resume"}` stop and
//!      restart packets without closing the socket (a muted player).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

/// The one codec so far: 16-bit little-endian PCM, interleaved.
pub const CODEC_PCM_S16LE: &str = "pcm_s16le";

/// Packets the channel holds: about 320 ms of 20 ms packets. A listener
/// further behind than that skips ahead, losing only the oldest sound.
const CHANNEL_PACKETS: usize = 16;

/// Microseconds since the server started: the packets' capture times.
pub fn now_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// What the capture side produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioFormat {
    fn config_json(&self) -> String {
        format!(
            r#"{{"type":"config","codec":"{}","sampleRate":{},"channels":{}}}"#,
            CODEC_PCM_S16LE, self.sample_rate, self.channels
        )
    }
}

/// One packet of captured sound, broadcast to every listener.
#[derive(Clone)]
pub struct AudioPacket {
    /// When it was captured, in µs since the server started.
    pub ts_us: u64,
    /// Interleaved 16-bit little-endian samples, in the current format.
    pub data: Arc<Vec<u8>>,
}

#[derive(Clone)]
enum AudioEvent {
    Format(AudioFormat),
    Packet(AudioPacket),
}

/// Where the capture thread sends its output, and how it learns whether
/// anyone is listening.
#[derive(Clone)]
pub struct AudioSink {
    tx: broadcast::Sender<AudioEvent>,
    listeners: Arc<AtomicUsize>,
    format: Arc<Mutex<Option<AudioFormat>>>,
}

impl AudioSink {
    fn new() -> Self {
        let (tx, _rx) = broadcast::channel(CHANNEL_PACKETS);
        Self {
            tx,
            listeners: Arc::new(AtomicUsize::new(0)),
            format: Arc::new(Mutex::new(None)),
        }
    }

    /// Announce the format of the packets that follow. Sent to listeners
    /// only when it changes.
    pub fn set_format(&self, f: AudioFormat) {
        let mut cur = self.format.lock().unwrap();
        if *cur != Some(f) {
            *cur = Some(f);
            let _ = self.tx.send(AudioEvent::Format(f));
        }
    }

    pub fn send(&self, p: AudioPacket) {
        let _ = self.tx.send(AudioEvent::Packet(p));
    }

    /// Whether anyone is listening (and not paused). Capture stops when no one is.
    pub fn has_listeners(&self) -> bool {
        self.listeners.load(Ordering::Relaxed) > 0
    }

    fn format(&self) -> Option<AudioFormat> {
        *self.format.lock().unwrap()
    }
}

/// Told when a listener starts or stops, with its address, so the session
/// can be let know who is hearing the computer.
pub type ListenerNotice = Arc<dyn Fn(String, bool) + Send + Sync>;

/// Bind the audio WebSocket on `addr` and return the sink capture feeds.
/// Returns once listening; listeners are served in the background.
pub async fn start_server(
    addr: &str,
    security: Arc<crate::security::Security>,
    notice: ListenerNotice,
) -> Result<AudioSink> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot bind audio listener on {}", addr))?;
    let sink = AudioSink::new();

    let accept_sink = sink.clone();
    tokio::spawn(async move {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    warn!("audio accept error: {}", e);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let sink = accept_sink.clone();
            let security = security.clone();
            let notice = notice.clone();
            tokio::spawn(async move {
                if let Err(e) = serve_listener(stream, peer, sink, security, notice).await {
                    info!("audio listener {} ended: {}", peer, e);
                }
            });
        }
    });

    Ok(sink)
}

/// Counts a listener in while it's active, and out however it stops.
struct Listening {
    count: Arc<AtomicUsize>,
    on: bool,
}

impl Listening {
    fn set(&mut self, on: bool) {
        if on != self.on {
            if on {
                self.count.fetch_add(1, Ordering::Relaxed);
            } else {
                self.count.fetch_sub(1, Ordering::Relaxed);
            }
            self.on = on;
        }
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.set(false);
    }
}

async fn serve_listener(
    stream: tokio::net::TcpStream,
    peer: std::net::SocketAddr,
    sink: AudioSink,
    security: Arc<crate::security::Security>,
    notice: ListenerNotice,
) -> Result<()> {
    // Small packets, sent as they come: don't let Nagle hold them back.
    stream.set_nodelay(true).ok();
    let ws = tokio_tungstenite::accept_async(stream).await?;
    let (mut write, mut read) = ws.split();
    if security.required() {
        let first = tokio::time::timeout(Duration::from_secs(10), read.next()).await;
        let ok = match first {
            Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<serde_json::Value>(&t)
                .ok()
                .and_then(|v| v.get("ticket").and_then(|t| t.as_str()).map(|t| security.ticket_ok(t)))
                .unwrap_or(false),
            _ => false,
        };
        if !ok {
            let _ = write.send(Message::Text(r#"{"type":"auth_failed"}"#.to_string())).await;
            bail!("no valid ticket");
        }
    }

    info!("audio listener connected: {}", peer);
    notice(peer.ip().to_string(), true);
    let result = stream_to(&mut write, &mut read, &sink).await;
    notice(peer.ip().to_string(), false);
    info!("audio listener disconnected: {}", peer);
    result
}

async fn stream_to<W, R>(write: &mut W, read: &mut R, sink: &AudioSink) -> Result<()>
where
    W: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let mut rx = sink.tx.subscribe();
    let mut listening = Listening { count: sink.listeners.clone(), on: false };
    listening.set(true);

    if let Some(f) = sink.format() {
        write.send(Message::Text(f.config_json())).await?;
    }
    let mut paused = false;
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(AudioEvent::Format(f)) => write.send(Message::Text(f.config_json())).await?,
                Ok(AudioEvent::Packet(p)) => {
                    if paused {
                        continue;
                    }
                    let mut buf = Vec::with_capacity(8 + p.data.len());
                    buf.extend_from_slice(&p.ts_us.to_le_bytes());
                    buf.extend_from_slice(&p.data);
                    write.send(Message::Binary(buf)).await?;
                }
                // Fell behind: the oldest packets are gone; carry on from here.
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            msg = read.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    let kind = serde_json::from_str::<serde_json::Value>(&t)
                        .ok()
                        .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_owned));
                    match kind.as_deref() {
                        Some("pause") => { paused = true; listening.set(false); }
                        Some("resume") => { paused = false; listening.set(true); }
                        _ => {}
                    }
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e.into()),
            },
        }
    }
    Ok(())
}

/// Mixes one frame of `channels` interleaved samples down to stereo (or
/// mono), using each channel's speaker position from the WAVEFORMATEXTENSIBLE
/// channel mask. Weights are worked out once per format.
#[derive(Clone, Debug)]
pub struct Downmix {
    /// (left, right) weight for each input channel.
    weights: Vec<(f32, f32)>,
    mono: bool,
}

// Speaker position bits (ksmedia.h).
const SPEAKER_FRONT_LEFT: u32 = 0x1;
const SPEAKER_FRONT_RIGHT: u32 = 0x2;
const SPEAKER_FRONT_CENTER: u32 = 0x4;
const SPEAKER_LOW_FREQUENCY: u32 = 0x8;
const SPEAKER_BACK_LEFT: u32 = 0x10;
const SPEAKER_BACK_RIGHT: u32 = 0x20;
const SPEAKER_FRONT_LEFT_OF_CENTER: u32 = 0x40;
const SPEAKER_FRONT_RIGHT_OF_CENTER: u32 = 0x80;
const SPEAKER_BACK_CENTER: u32 = 0x100;
const SPEAKER_SIDE_LEFT: u32 = 0x200;
const SPEAKER_SIDE_RIGHT: u32 = 0x400;

impl Downmix {
    /// `mask` 0 means "no positions given": 1 channel is mono, 2 are left and
    /// right, more are taken in the standard order.
    pub fn new(channels: u16, mask: u32, mono: bool) -> Self {
        const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let channels = channels.max(1) as usize;
        let weights = if channels == 1 {
            vec![(1.0, 1.0)]
        } else {
            let mask = if mask == 0 {
                // The standard order: FL FR FC LFE BL BR FLC FRC BC SL SR ...
                if channels >= 32 { u32::MAX } else { (1u32 << channels) - 1 }
            } else {
                mask
            };
            let mut w = Vec::with_capacity(channels);
            for bit in 0..32 {
                if w.len() == channels {
                    break;
                }
                let b = 1u32 << bit;
                if mask & b == 0 {
                    continue;
                }
                w.push(match b {
                    SPEAKER_FRONT_LEFT => (1.0, 0.0),
                    SPEAKER_FRONT_RIGHT => (0.0, 1.0),
                    SPEAKER_FRONT_CENTER => (H, H),
                    SPEAKER_LOW_FREQUENCY => (0.0, 0.0),
                    SPEAKER_BACK_LEFT | SPEAKER_SIDE_LEFT | SPEAKER_FRONT_LEFT_OF_CENTER => (H, 0.0),
                    SPEAKER_BACK_RIGHT | SPEAKER_SIDE_RIGHT | SPEAKER_FRONT_RIGHT_OF_CENTER => (0.0, H),
                    SPEAKER_BACK_CENTER => (0.5, 0.5),
                    _ => (0.5, 0.5),
                });
            }
            // A mask with fewer positions than channels: the rest go to both sides.
            w.resize(channels, (0.5, 0.5));
            w
        };
        Self { weights, mono }
    }

    pub fn out_channels(&self) -> u16 {
        if self.mono { 1 } else { 2 }
    }

    /// Mix `frame` (one sample per input channel, -1.0..=1.0) and append the
    /// result as 16-bit little-endian samples.
    pub fn push_frame(&self, frame: &[f32], out: &mut Vec<u8>) {
        let (mut l, mut r) = (0.0f32, 0.0f32);
        for (s, (wl, wr)) in frame.iter().zip(&self.weights) {
            l += s * wl;
            r += s * wr;
        }
        if self.mono {
            push_s16(out, if self.weights.len() == 1 { l } else { (l + r) * 0.5 });
        } else {
            push_s16(out, l);
            push_s16(out, r);
        }
    }
}

fn push_s16(out: &mut Vec<u8>, s: f32) {
    let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    out.extend_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s16(b: &[u8]) -> Vec<i16> {
        b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
    }

    #[test]
    fn stereo_passes_through() {
        let d = Downmix::new(2, 0, false);
        let mut out = Vec::new();
        d.push_frame(&[0.5, -0.25], &mut out);
        assert_eq!(s16(&out), vec![16384, -8192]);
    }

    #[test]
    fn mono_source_goes_to_both_sides() {
        let d = Downmix::new(1, 0, false);
        let mut out = Vec::new();
        d.push_frame(&[0.5], &mut out);
        assert_eq!(s16(&out), vec![16384, 16384]);
    }

    #[test]
    fn five_one_keeps_centre_and_drops_lfe() {
        // FL FR FC LFE BL BR
        let d = Downmix::new(6, 0x3F, false);
        let mut out = Vec::new();
        d.push_frame(&[0.0, 0.0, 0.5, 1.0, 0.0, 0.0], &mut out);
        let v = s16(&out);
        assert_eq!(v[0], v[1]);
        assert!((11000..12000).contains(&v[0]), "{v:?}"); // 0.5 * 0.707
    }

    #[test]
    fn downmix_to_mono_and_clamps() {
        let d = Downmix::new(2, 0, true);
        assert_eq!(d.out_channels(), 1);
        let mut out = Vec::new();
        d.push_frame(&[1.0, 0.0], &mut out);
        d.push_frame(&[4.0, 4.0], &mut out);
        assert_eq!(s16(&out), vec![16384, 32767]);
    }

    #[test]
    fn config_names_the_format() {
        let f = AudioFormat { sample_rate: 44100, channels: 2 };
        let v: serde_json::Value = serde_json::from_str(&f.config_json()).unwrap();
        assert_eq!(v["codec"], "pcm_s16le");
        assert_eq!(v["sampleRate"], 44100);
        assert_eq!(v["channels"], 2);
    }
}
