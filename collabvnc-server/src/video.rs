//! H.264 video streaming for the WebCodecs pipeline — the encoder-agnostic half.
//!
//! This is a WebSocket server that fans encoded access units out to every
//! viewer. Encoders push into a [`VideoSink`]:
//!   * macOS — VideoToolbox on the media engine, fed straight from
//!     ScreenCaptureKit surfaces (`macos::encode`). Hardware, always built.
//!   * elsewhere — OpenH264 in software, reading the shared `Surface`
//!     (`video_sw`, behind the `video` feature).
//!
//! Wire protocol (per WebSocket connection):
//!   1. one TEXT frame: `{"type":"config","codec":"avc1.PPCCLL"}`. When the
//!      encoder supplies it, the codec string is read out of the stream's own
//!      SPS, so it always matches what is actually being sent.
//!   2. then BINARY frames: `[1-byte keyframe flag][Annex-B H.264 access unit]`.
//!      Nothing is forwarded until a keyframe is available, so the decoder
//!      always begins on an IDR.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::SinkExt;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

/// Codec string used when the encoder can't say: Constrained Baseline @ L5.1,
/// which is what OpenH264 produces and covers up to ~4K.
const DEFAULT_CODEC: &str = "avc1.42E033";

/// One encoded access unit, broadcast to every connected viewer.
#[derive(Clone)]
pub struct VideoChunk {
    pub keyframe: bool,
    /// `avc1.PPCCLL` derived from this keyframe's SPS, if the encoder knows it.
    pub codec: Option<Arc<str>>,
    pub data: Arc<Vec<u8>>,
}

/// Where an encoder sends its output, and how it learns whether anyone is
/// watching and whether a viewer needs a keyframe.
#[derive(Clone)]
pub struct VideoSink {
    tx: broadcast::Sender<VideoChunk>,
    force_key: Arc<AtomicBool>,
    viewers: Arc<AtomicUsize>,
}

impl VideoSink {
    fn new() -> Self {
        // Capacity bounds how far a slow viewer can lag before it's resynced
        // with a fresh keyframe.
        let (tx, _rx) = broadcast::channel::<VideoChunk>(8);
        Self {
            tx,
            force_key: Arc::new(AtomicBool::new(true)),
            viewers: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// A sink with no WebSocket server behind it — the caller reads the output
    /// itself. Counts as permanently watched, so the encoder always runs.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn local() -> (Self, broadcast::Receiver<VideoChunk>) {
        let sink = Self::new();
        sink.viewers.store(1, Ordering::Relaxed);
        let rx = sink.tx.subscribe();
        (sink, rx)
    }

    pub fn send(&self, chunk: VideoChunk) {
        let _ = self.tx.send(chunk);
    }

    /// True — once — when a viewer needs a keyframe to start or resync.
    pub fn take_key_request(&self) -> bool {
        self.force_key.swap(false, Ordering::Relaxed)
    }

    /// Ask the encoder for a keyframe on its next frame.
    pub fn request_keyframe(&self) {
        self.force_key.store(true, Ordering::Relaxed);
    }

    /// Whether anyone is watching. Encoders idle when no one is.
    pub fn has_viewers(&self) -> bool {
        self.viewers.load(Ordering::Relaxed) > 0
    }
}

/// Bind the video WebSocket on `addr` and return the sink encoders feed.
/// Returns once listening; viewers are served in the background.
pub async fn start_server(addr: &str) -> Result<VideoSink> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot bind video listener on {}", addr))?;
    let sink = VideoSink::new();

    let accept_sink = sink.clone();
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
            let sink = accept_sink.clone();
            tokio::spawn(async move {
                info!("video viewer connected: {}", peer);
                if let Err(e) = serve_viewer(stream, sink).await {
                    info!("video viewer {} ended: {}", peer, e);
                }
            });
        }
    });

    Ok(sink)
}

/// Decrements the viewer count however `serve_viewer` exits.
struct ViewerGuard(Arc<AtomicUsize>);

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn serve_viewer(stream: tokio::net::TcpStream, sink: VideoSink) -> Result<()> {
    stream.set_nodelay(true).ok();
    let ws = tokio_tungstenite::accept_async(stream).await?;
    let (mut write, _read) = futures_util::StreamExt::split(ws);

    let mut rx = sink.tx.subscribe();
    sink.viewers.fetch_add(1, Ordering::Relaxed);
    let _guard = ViewerGuard(sink.viewers.clone());
    sink.request_keyframe();

    let mut configured = false;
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
                // The config goes out with the first keyframe, so the codec
                // string can come from that keyframe's own SPS.
                if !configured {
                    let codec = chunk.codec.as_deref().unwrap_or(DEFAULT_CODEC);
                    let cfg = format!(r#"{{"type":"config","codec":"{}"}}"#, codec);
                    write.send(Message::Text(cfg)).await?;
                    configured = true;
                    // The webview sets its decoder up asynchronously and drops
                    // anything that arrives first — this keyframe included. Ask
                    // for one more shortly after, rather than leaving the
                    // viewer black until the next periodic keyframe.
                    let resend = sink.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        resend.request_keyframe();
                    });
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
                sink.request_keyframe();
                started = false;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    Ok(())
}
