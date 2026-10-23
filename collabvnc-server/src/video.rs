//! H.264 video streaming for the WebCodecs pipeline (feature `video`).
//!
//! A dedicated thread reads the shared [`Surface`], converts RGBA → I420, and
//! H.264-encodes it with OpenH264. Encoded Annex-B access units are broadcast
//! to every viewer over a WebSocket; the webview decodes them with the
//! `VideoDecoder` (WebCodecs), which decodes in hardware on the client:
//! Media Foundation under WebView2, VideoToolbox under WKWebView.
//!
//! The ENCODE side here is software on every platform — OpenH264 on the CPU,
//! fed by a scalar RGBA→I420 conversion. On a macOS host the hardware path
//! would be a VideoToolbox VTCompressionSession taking the capture's
//! CVPixelBuffer directly, which would also drop the conversion; on Windows,
//! Media Foundation's H.264 encoder MFT. Neither is implemented.
//!
//! Wire protocol (per WebSocket connection):
//!   1. one TEXT frame: `{"type":"config","codec":"avc1.42E033","width":W,"height":H}`
//!   2. then BINARY frames: `[1-byte keyframe flag][Annex-B H.264 access unit]`
//!      The server only starts forwarding once a keyframe is available, so the
//!      decoder always begins on an IDR.
//!
//! NOTE: unverified in this environment (no Rust toolchain / no OpenH264 build).
//! OpenH264's `source` feature compiles the bundled Cisco encoder and needs
//! `nasm` (and a C toolchain) on the build machine.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use collabvnc_vnc::Surface;
use futures_util::SinkExt;
use openh264::encoder::{Encoder, FrameType};
use openh264::formats::YUVSource;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};

/// One encoded access unit broadcast to all connected viewers.
#[derive(Clone)]
struct VideoChunk {
    keyframe: bool,
    data: Arc<Vec<u8>>,
}

/// Tightly-packed I420 buffer that implements OpenH264's [`YUVSource`].
/// Dimensions are always even (H.264 4:2:0 requires it), cropping 1px if needed.
struct I420 {
    w: usize,
    h: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl I420 {
    fn new(w: usize, h: usize) -> Self {
        let cw = w / 2;
        let ch = h / 2;
        Self {
            w,
            h,
            y: vec![0; w * h],
            u: vec![0; cw * ch],
            v: vec![0; cw * ch],
        }
    }

    /// Convert an RGBA frame (row stride `src_w * 4`) to I420 using BT.601
    /// studio-range coefficients, cropping to even dimensions.
    fn from_rgba(&mut self, rgba: &[u8], src_w: usize, src_h: usize) {
        let w = src_w & !1;
        let h = src_h & !1;
        if self.w != w || self.h != h {
            *self = I420::new(w, h);
        }
        let cw = w / 2;
        let stride = src_w * 4;

        for j in 0..h {
            let row = j * stride;
            for i in 0..w {
                let p = row + i * 4;
                let r = rgba[p] as i32;
                let g = rgba[p + 1] as i32;
                let b = rgba[p + 2] as i32;
                let y = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235);
                self.y[j * w + i] = y as u8;
            }
        }

        for j in (0..h).step_by(2) {
            for i in (0..w).step_by(2) {
                // Average the 2x2 block for chroma.
                let mut rs = 0i32;
                let mut gs = 0i32;
                let mut bs = 0i32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let p = (j + dy) * stride + (i + dx) * 4;
                        rs += rgba[p] as i32;
                        gs += rgba[p + 1] as i32;
                        bs += rgba[p + 2] as i32;
                    }
                }
                let (r, g, b) = (rs / 4, gs / 4, bs / 4);
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240);
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240);
                let ci = (j / 2) * cw + (i / 2);
                self.u[ci] = u as u8;
                self.v[ci] = v as u8;
            }
        }
    }
}

impl YUVSource for I420 {
    fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.w, self.w / 2, self.w / 2)
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.u
    }
    fn v(&self) -> &[u8] {
        &self.v
    }
}

/// Start the H.264 encoder thread + WebSocket server. Binds `addr` and returns
/// once listening; encode/serve continue in the background.
pub async fn start_video(surface: Arc<Mutex<Surface>>, addr: &str, fps: u32) -> Result<()> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot bind video listener on {}", addr))?;

    // Broadcast of encoded access units; capacity bounds how far a slow viewer
    // can lag before it's force-resynced with a fresh keyframe.
    let (tx, _rx) = broadcast::channel::<VideoChunk>(8);
    let force_key = Arc::new(AtomicBool::new(true));

    // --- Encoder thread (OpenH264 is Send; run off the async runtime) ---
    {
        let tx = tx.clone();
        let force_key = force_key.clone();
        std::thread::spawn(move || {
            if let Err(e) = encode_loop(surface, tx, force_key, fps) {
                error!("video encoder stopped: {:#}", e);
            }
        });
    }

    // --- WebSocket accept loop ---
    tokio::spawn(async move {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    warn!("video accept error: {}", e);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let rx = tx.subscribe();
            let force_key = force_key.clone();
            tokio::spawn(async move {
                info!("video viewer connected: {}", peer);
                if let Err(e) = serve_viewer(stream, rx, force_key).await {
                    info!("video viewer {} ended: {}", peer, e);
                }
            });
        }
    });

    Ok(())
}

fn encode_loop(
    surface: Arc<Mutex<Surface>>,
    tx: broadcast::Sender<VideoChunk>,
    force_key: Arc<AtomicBool>,
    fps: u32,
) -> Result<()> {
    let interval = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
    let keyint = fps.max(1) as u64 * 2; // periodic keyframe every ~2s

    let mut encoder = Encoder::new().context("OpenH264 encoder init failed")?;
    let mut i420 = I420::new(2, 2);
    let mut last_seq = 0u64;
    let mut frames = 0u64;

    loop {
        let start = Instant::now();
        let want_key = force_key.swap(false, Ordering::Relaxed) || frames % keyint == 0;

        // Convert under the lock (a few ms); skip if nothing changed and no
        // keyframe is due. Holding the lock avoids a full-frame clone.
        let encoded = {
            let s = surface.lock().unwrap();
            let (w, h) = (s.width as usize, s.height as usize);
            let seq = s.seq();
            if w < 2 || h < 2 || (seq == last_seq && !want_key) {
                None
            } else {
                last_seq = seq;
                i420.from_rgba(&s.rgba, w, h);
                drop(s);
                if want_key {
                    encoder.force_intra_frame();
                }
                match encoder.encode(&i420) {
                    Ok(bs) => {
                        let data = bs.to_vec();
                        if data.is_empty() {
                            None
                        } else {
                            let keyframe =
                                matches!(bs.frame_type(), FrameType::IDR | FrameType::I);
                            Some(VideoChunk {
                                keyframe,
                                data: Arc::new(data),
                            })
                        }
                    }
                    Err(e) => {
                        warn!("h264 encode error: {}", e);
                        None
                    }
                }
            }
        };

        if let Some(chunk) = encoded {
            let _ = tx.send(chunk);
            frames += 1;
        }

        let elapsed = start.elapsed();
        if elapsed < interval {
            std::thread::sleep(interval - elapsed);
        }
    }
}

async fn serve_viewer(
    stream: tokio::net::TcpStream,
    mut rx: broadcast::Receiver<VideoChunk>,
    force_key: Arc<AtomicBool>,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    let ws = tokio_tungstenite::accept_async(stream).await?;
    let (mut write, _read) = futures_util::StreamExt::split(ws);

    // The codec string advertises Constrained Baseline @ L5.1 (covers up to
    // ~4K); the webview verifies support and falls back if not.
    let cfg = r#"{"type":"config","codec":"avc1.42E033"}"#;
    write.send(Message::Text(cfg.to_string())).await?;

    // Ask the encoder for a fresh keyframe so this viewer can start decoding.
    force_key.store(true, Ordering::Relaxed);

    let mut started = false;
    loop {
        match rx.recv().await {
            Ok(chunk) => {
                if !started {
                    if !chunk.keyframe {
                        continue; // wait for the first IDR
                    }
                    started = true;
                }
                let mut buf = Vec::with_capacity(chunk.data.len() + 1);
                buf.push(if chunk.keyframe { 1u8 } else { 0u8 });
                buf.extend_from_slice(&chunk.data);
                if write.send(Message::Binary(buf)).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                // Viewer fell behind — request a keyframe and re-sync.
                force_key.store(true, Ordering::Relaxed);
                started = false;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    Ok(())
}
