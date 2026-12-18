//! VNC (RFB) server.
//!
//! Two things live here:
//!
//! 1. [`VncServer`] / [`VncServerConfig`] — the original lightweight handles
//!    referenced by the Tauri app. Kept for API compatibility.
//!
//! 2. The real **RFB 3.8 server** used by the `collabvnc-server` binary to host
//!    a live screen: [`Surface`] (the authoritative framebuffer with per-tile
//!    version tracking), [`serve`] (the TCP accept loop + per-client protocol),
//!    and [`InputSink`] (where decoded pointer/key events are delivered).
//!
//! Performance model:
//! - The screen is split into 64×64 tiles. Capture diffs each tile and stamps
//!   the ones that changed with a monotonically increasing sequence number.
//! - Each connected client remembers the sequence number it last acknowledged,
//!   so on every incremental `FramebufferUpdateRequest` it receives *only* the
//!   tiles that changed since — correct for any number of simultaneous clients.
//! - Tiles are encoded as Tight: a solid tile becomes a 4-byte "fill", anything
//!   else is zlib-compressed (copy filter) over a per-client persistent stream.
//!   This is byte-for-byte what `vnc_protocol.rs` already decodes.

use anyhow::{bail, Result};
use collabvnc_core::auth::{self, Gate};
use collabvnc_core::{CursorPosition, VncFrame};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

// ===========================================================================
// Compatibility shim: the original VncServer handle used by the Tauri app.
// It does not host anything itself; the real server is `serve()` below.
// ===========================================================================

/// VNC server configuration
#[derive(Debug, Clone)]
pub struct VncServerConfig {
    pub host: String,
    pub port: u16,
    pub display: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub frame_rate: u32,
}

impl Default for VncServerConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 5900,
            display: ":0".to_string(),
            username: None,
            password: None,
            frame_rate: 30,
        }
    }
}

/// Lightweight VNC server handle (compatibility surface for the Tauri app).
pub struct VncServer {
    config: VncServerConfig,
    _frame_receiver: mpsc::Receiver<VncFrame>,
    _cursor_receiver: mpsc::Receiver<CursorPosition>,
    frame_sender: mpsc::Sender<VncFrame>,
    cursor_sender: mpsc::Sender<CursorPosition>,
    running: Arc<std::sync::atomic::AtomicBool>,
}

impl VncServer {
    /// Create a new VNC server handle.
    pub fn new(config: VncServerConfig) -> Self {
        let (frame_sender, frame_receiver) = mpsc::channel(100);
        let (cursor_sender, cursor_receiver) = mpsc::channel(100);
        Self {
            config,
            _frame_receiver: frame_receiver,
            _cursor_receiver: cursor_receiver,
            frame_sender,
            cursor_sender,
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Get a frame sender handle.
    pub fn frame_sender(&self) -> mpsc::Sender<VncFrame> {
        self.frame_sender.clone()
    }

    /// Get a cursor sender handle.
    pub fn cursor_sender(&self) -> mpsc::Sender<CursorPosition> {
        self.cursor_sender.clone()
    }

    /// Mark the handle as running.
    pub async fn start(&mut self) -> Result<()> {
        self.running
            .store(true, std::sync::atomic::Ordering::Relaxed);
        info!(
            "VNC server handle started for {}:{}",
            self.config.host, self.config.port
        );
        Ok(())
    }

    /// Stop the handle.
    pub async fn stop(&mut self) {
        self.running
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Compatibility no-op.
    pub async fn host(&self) -> Result<()> {
        Ok(())
    }

    /// Compatibility no-op.
    pub async fn unhost(&self) {}
}

// ===========================================================================
// RFB 3.8 server
// ===========================================================================

const TILE: usize = 64;

/// How long a VNC client can go without asking for an update before it stops
/// counting as a reader of the surface (see [`SurfaceViewer::set_active`]).
const IDLE_VIEWER_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

const ENC_RAW: i32 = 0;
const ENC_TIGHT: i32 = 7;
const ENC_DESKTOP_SIZE: i32 = -223;

/// Tight requires data shorter than this to be sent uncompressed (no length
/// prefix, no zlib). Must match the decoder in `vnc_protocol.rs`.
const TIGHT_MIN_TO_COMPRESS: usize = 12;

/// Receives input events decoded from connected clients.
///
/// Implementations typically forward to an OS input-injection backend. Methods
/// are called from async tasks and must not block for long.
pub trait InputSink: Send + Sync + 'static {
    /// Pointer state from one client (`client`, see [`InputClient`]):
    /// `buttons` is that client's RFB button bitmask (bit0 left, bit1 middle,
    /// bit2 right, bit3 wheel-up, bit4 wheel-down), `x`/`y` in pixels. Each
    /// client's mask is its own: one viewer moving with no buttons down must
    /// not release a button another is holding.
    fn pointer(&self, client: u64, buttons: u8, x: u16, y: u16);
    /// Key event from one client. `keysym` is an X11 keysym. Like buttons,
    /// held keys are per client, so a viewer that leaves can have the keys it
    /// still held let go of.
    fn key(&self, client: u64, down: bool, keysym: u32);
    /// Clipboard text from a client (ClientCutText) → set the host clipboard.
    fn clipboard(&self, _text: String) {}
    /// The client has gone: release whatever buttons and keys it still held
    /// down.
    fn client_gone(&self, _client: u64) {}
}

/// A no-op input sink (view-only servers).
pub struct NullInput;
impl InputSink for NullInput {
    fn pointer(&self, _client: u64, _buttons: u8, _x: u16, _y: u16) {}
    fn key(&self, _client: u64, _down: bool, _keysym: u32) {}
}

/// One connection's way into an [`InputSink`]: tags its pointer and key
/// events with the connection's own id, and on drop (the connection's reader
/// ending or being aborted) tells the sink it's gone, so a button or key held
/// at disconnect isn't left down on the host.
pub struct InputClient {
    sink: Arc<dyn InputSink>,
    id: u64,
}

impl InputClient {
    pub fn new(sink: Arc<dyn InputSink>) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self { sink, id }
    }
    pub fn pointer(&self, buttons: u8, x: u16, y: u16) {
        self.sink.pointer(self.id, buttons, x, y);
    }
    pub fn key(&self, down: bool, keysym: u32) {
        self.sink.key(self.id, down, keysym);
    }
    pub fn clipboard(&self, text: String) {
        self.sink.clipboard(text);
    }
}

impl Drop for InputClient {
    fn drop(&mut self) {
        self.sink.client_gone(self.id);
    }
}

/// The authoritative framebuffer shared between the capture loop (writer) and
/// every client encoder (readers).
///
/// Stored as RGBA8888. A 64×64 tile grid records, per tile, the `seq` at which
/// it last changed; `seq` increases by one for every frame that touched at
/// least one tile. `size_gen` bumps whenever the desktop is resized.
pub struct Surface {
    pub width: u16,
    pub height: u16,
    /// `width * height * 4` bytes, RGBA.
    pub rgba: Vec<u8>,
    cols: usize,
    rows: usize,
    tile_seq: Vec<u64>,
    seq: u64,
    size_gen: u64,
    /// Clients currently reading this surface (see [`SurfaceViewer`]).
    viewers: usize,
    /// How many times the capture has written a frame in, changed or not:
    /// a reader that just started waits for this to move to know the frame
    /// is current.
    reads: u64,
}

/// Counts a client as reading the surface for as long as it's held, so a
/// capture path that has to copy pixels to the CPU for the surface can skip
/// that work while nobody reads them. A client that's connected but not
/// asking for updates (the desktop client pauses a session's tiles while it
/// shows that session as H.264 video) can stop counting with
/// [`SurfaceViewer::set_active`].
pub struct SurfaceViewer {
    surface: Arc<Mutex<Surface>>,
    active: bool,
}

impl SurfaceViewer {
    pub fn new(surface: &Arc<Mutex<Surface>>) -> Self {
        surface.lock().unwrap().viewers += 1;
        Self { surface: surface.clone(), active: true }
    }

    /// Count this client as reading (`true`) or not. When it starts reading
    /// again, the capture brings the surface up to date on its next frame or
    /// idle tick, and the client's incremental update carries the difference.
    pub fn set_active(&mut self, active: bool) {
        if active == self.active {
            return;
        }
        self.active = active;
        if let Ok(mut s) = self.surface.lock() {
            if active {
                s.viewers += 1;
            } else {
                s.viewers = s.viewers.saturating_sub(1);
            }
        }
    }
}

impl Drop for SurfaceViewer {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut s) = self.surface.lock() {
                s.viewers = s.viewers.saturating_sub(1);
            }
        }
    }
}

/// A BGRA pixel (as a little-endian word) in the surface's RGBA order, opaque.
#[inline(always)]
fn bgra_to_rgba(v: u32) -> u32 {
    (v & 0x0000_ff00) | ((v >> 16) & 0xff) | ((v & 0xff) << 16) | 0xff00_0000
}

/// Whether a BGRA source row differs from an RGBA surface row of the same
/// length. Branch-free over the row so it vectorises (NEON, SSE/AVX): a
/// 64-pixel tile row is a handful of instructions instead of 64 byte-by-byte
/// comparisons with an early exit each.
#[inline]
fn row_differs(src: &[u8], dst: &[u8]) -> bool {
    let mut acc = 0u32;
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact(4)) {
        let s = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let d = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
        acc |= bgra_to_rgba(s) ^ d;
    }
    // Colour only: the surface's alpha is always opaque once written, and a
    // fresh (zeroed) surface counts as matching a black frame.
    acc & 0x00ff_ffff != 0
}

/// Copy a BGRA row into an RGBA row of the same length, alpha forced opaque.
#[inline]
fn copy_row(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        let v = bgra_to_rgba(u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
        d.copy_from_slice(&v.to_le_bytes());
    }
}

impl Surface {
    pub fn new(width: u16, height: u16) -> Self {
        let cols = (width as usize + TILE - 1) / TILE;
        let rows = (height as usize + TILE - 1) / TILE;
        Self {
            width,
            height,
            rgba: vec![0u8; width as usize * height as usize * 4],
            cols,
            rows,
            tile_seq: vec![1u64; cols.max(1) * rows.max(1)],
            seq: 1,
            size_gen: 1,
            viewers: 0,
            reads: 0,
        }
    }

    /// How many clients are reading the surface right now.
    pub fn viewers(&self) -> usize {
        self.viewers
    }

    pub fn dims(&self) -> (u16, u16) {
        (self.width, self.height)
    }
    /// See the `reads` field.
    pub fn reads(&self) -> u64 {
        self.reads
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }
    pub fn size_gen(&self) -> u64 {
        self.size_gen
    }

    /// The tiles that changed after `since` (a [`Surface::seq`]) inside
    /// `within` (x, y, w, h; everywhere when `None`): how many, and the
    /// rectangle around them. Reads only the tile stamps, never the pixels.
    pub fn changes_since(&self, since: u64, within: Option<(u32, u32, u32, u32)>) -> (usize, Option<(u32, u32, u32, u32)>) {
        let (wx, wy, ww, wh) = within.unwrap_or((0, 0, self.width as u32, self.height as u32));
        let t = TILE as u32;
        let (c0, r0) = ((wx / t) as usize, (wy / t) as usize);
        let c1 = (((wx + ww + t - 1) / t) as usize).min(self.cols);
        let r1 = (((wy + wh + t - 1) / t) as usize).min(self.rows);
        let (mut n, mut bx0, mut by0, mut bx1, mut by1) = (0usize, u32::MAX, u32::MAX, 0u32, 0u32);
        for r in r0..r1 {
            for c in c0..c1 {
                if self.tile_seq[r * self.cols + c] > since {
                    n += 1;
                    bx0 = bx0.min(c as u32 * t);
                    by0 = by0.min(r as u32 * t);
                    bx1 = bx1.max(((c as u32 + 1) * t).min(self.width as u32));
                    by1 = by1.max(((r as u32 + 1) * t).min(self.height as u32));
                }
            }
        }
        (n, (n > 0).then(|| (bx0, by0, bx1 - bx0, by1 - by0)))
    }

    fn resize(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;
        self.cols = (width as usize + TILE - 1) / TILE;
        self.rows = (height as usize + TILE - 1) / TILE;
        self.rgba = vec![0u8; width as usize * height as usize * 4];
        self.seq += 1;
        self.tile_seq = vec![self.seq; self.cols.max(1) * self.rows.max(1)];
        self.size_gen += 1;
    }

    /// Update from a captured **BGRA** buffer (byte order B,G,R,A — what
    /// `scrap`/DXGI delivers) with `stride` bytes per row. Only tiles whose
    /// pixels actually changed are rewritten and re-stamped. Returns `true`
    /// if anything changed.
    pub fn update_bgra(&mut self, src: &[u8], stride: usize, src_w: u16, src_h: u16) -> bool {
        self.reads = self.reads.wrapping_add(1);
        if src_w != self.width || src_h != self.height {
            self.resize(src_w, src_h);
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let dst_stride = w * 4;
        let next_seq = self.seq.wrapping_add(1).max(1);
        let mut any = false;
        let cols = self.cols;
        // Which tiles of the current band have changed.
        let mut changed = vec![false; cols];

        // A band of tiles at a time, walked row by row: both buffers are read
        // front to back, which the prefetcher keeps up with. Walking tile by
        // tile instead jumps between 64 rows of two large buffers and costs
        // about three times as long at 5K.
        for trow in 0..self.rows {
            let y0 = trow * TILE;
            let y1 = (y0 + TILE).min(h);
            changed.fill(false);

            // Pass 1: detect change (read-only). A tile already known to have
            // changed isn't compared again.
            for y in y0..y1 {
                let src_row = &src[y * stride..][..w * 4];
                let dst_row = &self.rgba[y * dst_stride..][..w * 4];
                for (tcol, flag) in changed.iter_mut().enumerate() {
                    if !*flag {
                        let (a, b) = (tcol * TILE * 4, ((tcol + 1) * TILE).min(w) * 4);
                        *flag = row_differs(&src_row[a..b], &dst_row[a..b]);
                    }
                }
            }
            if !changed.contains(&true) {
                continue;
            }

            // Pass 2: copy the changed tiles, again row by row.
            for y in y0..y1 {
                let src_row = &src[y * stride..][..w * 4];
                let dst_row = &mut self.rgba[y * dst_stride..][..w * 4];
                for (tcol, _) in changed.iter().enumerate().filter(|(_, c)| **c) {
                    let (a, b) = (tcol * TILE * 4, ((tcol + 1) * TILE).min(w) * 4);
                    copy_row(&src_row[a..b], &mut dst_row[a..b]);
                }
            }
            for (tcol, _) in changed.iter().enumerate().filter(|(_, c)| **c) {
                self.tile_seq[trow * cols + tcol] = next_seq;
            }
            any = true;
        }

        if any {
            self.seq = next_seq;
        }
        any
    }
}

/// Options controlling how the server encodes frames.
#[derive(Debug, Clone, Copy)]
pub struct ServeOpts {
    /// Force Raw encoding instead of Tight. Larger on the wire but trivially
    /// correct — useful for debugging.
    pub raw: bool,
    /// JPEG quality (1–100) for "rich" rectangles. `None` = fully lossless
    /// (zlib only). `Some(q)` trades a little fidelity for video-grade speed.
    pub jpeg_quality: Option<u8>,
}

/// The JPEG quality every connection uses from now on, in place of
/// `ServeOpts::jpeg_quality`: the host's picture setting, changed while it
/// runs. 0 leaves `ServeOpts` in charge. Lossless (`None`) stays lossless.
static JPEG_QUALITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_jpeg_quality(quality: u8) {
    JPEG_QUALITY.store(quality.min(100), std::sync::atomic::Ordering::Relaxed);
}

/// The quality to encode with: `opts`, unless the picture setting says otherwise.
fn jpeg_quality(opts: ServeOpts) -> Option<u8> {
    let q = opts.jpeg_quality?;
    match JPEG_QUALITY.load(std::sync::atomic::Ordering::Relaxed) {
        0 => Some(q),
        set => Some(set),
    }
}

impl Default for ServeOpts {
    fn default() -> Self {
        Self {
            raw: false,
            jpeg_quality: Some(80),
        }
    }
}

/// Rectangles smaller than this (in pixels) skip JPEG: its header overhead and
/// blur aren't worth it for tiny/sharp regions — they go through zlib instead.
const JPEG_MIN_AREA: usize = 256;

/// JPEG-encode an RGB rectangle with full-resolution colour (4:4:4).
/// `jpeg-encoder` halves the chroma (4:2:0) below quality 90, which smears
/// coloured text and the edges of UI elements on a desktop; the extra bytes
/// for full chroma are worth it here.
fn encode_jpeg(rgb: &[u8], w: u16, h: u16, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new(&mut out, quality);
    enc.set_sampling_factor(SamplingFactor::F_1_1);
    enc.encode(rgb, w, h, JpegColorType::Rgb).ok()?;
    (!out.is_empty()).then_some(out)
}

/// Accept loop: hosts `surface` to every client that connects to `listener`.
///
/// `frame_rx` is signalled (value = latest `Surface::seq`) whenever the capture
/// loop produces a new frame, so idle clients wake immediately. Decoded input
/// is delivered to `input`.
pub async fn serve(
    listener: TcpListener,
    surface: Arc<Mutex<Surface>>,
    frame_rx: watch::Receiver<u64>,
    input: Arc<dyn InputSink>,
    clip_rx: watch::Receiver<String>,
    desktop_name: String,
    opts: ServeOpts,
    gate: Arc<Gate>,
) -> Result<()> {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                warn!("vnc accept error: {}", e);
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let surface = surface.clone();
        let frame_rx = frame_rx.clone();
        let input = input.clone();
        let clip_rx = clip_rx.clone();
        let name = desktop_name.clone();
        let gate = gate.clone();
        tokio::spawn(async move {
            info!("vnc client connected: {}", peer);
            match handle_client(stream, surface, frame_rx, input, clip_rx, name, opts, gate).await {
                Ok(()) => info!("vnc client disconnected: {}", peer),
                Err(e) => warn!("vnc client {} ended: {}", peer, e),
            }
        });
    }
}

/// The RFB security handshake. Without a password: type 1 (None), as before.
/// With one: CollabVNC's own login (type 99: the full password, PBKDF2 and a
/// fresh challenge, as on the collaboration channel), plus standard VNC
/// authentication (type 2: DES, first 8 characters) for standard viewers when
/// the server allows them. Errors when the viewer isn't let in.
async fn rfb_security(
    reader: &mut BufReader<OwnedReadHalf>,
    wh: &mut OwnedWriteHalf,
    gate: &Gate,
    peer_ip: Option<std::net::IpAddr>,
) -> Result<()> {
    let Some(login) = &gate.login else {
        wh.write_all(&[1u8, 1u8]).await?; // count = 1, then type 1 (None)
        wh.flush().await?;
        let mut chosen = [0u8; 1];
        reader.read_exact(&mut chosen).await?;
        // SecurityResult: OK (RFB 3.8 sends it even for None).
        wh.write_all(&[0u8; 4]).await?;
        wh.flush().await?;
        return Ok(());
    };
    if let Some(ip) = peer_ip {
        if gate.locked_out(ip) {
            // No security types: the reason follows.
            let why = b"too many wrong passwords; try again in a minute";
            wh.write_all(&[0u8]).await?;
            wh.write_all(&(why.len() as u32).to_be_bytes()).await?;
            wh.write_all(why).await?;
            wh.flush().await?;
            bail!("refused {}: too many wrong passwords", ip);
        }
    }
    let vnc = login.vnc_bytes();
    let mut types = vec![auth::RFB_SECURITY_TYPE];
    if vnc.is_some() {
        types.push(2);
    }
    wh.write_all(&[types.len() as u8]).await?;
    wh.write_all(&types).await?;
    wh.flush().await?;
    let mut chosen = [0u8; 1];
    reader.read_exact(&mut chosen).await?;

    let ok = match chosen[0] {
        auth::RFB_SECURITY_TYPE => {
            // [u8 salt length][salt][u32 rounds][16-byte challenge] -> 32-byte proof.
            let salt = login.salt_bytes();
            let challenge = auth::random_bytes(16);
            wh.write_all(&[salt.len() as u8]).await?;
            wh.write_all(&salt).await?;
            wh.write_all(&login.iterations.to_be_bytes()).await?;
            wh.write_all(&challenge).await?;
            wh.flush().await?;
            let mut answer = [0u8; 32];
            reader.read_exact(&mut answer).await?;
            gate.check(&challenge, &answer)
        }
        2 if vnc.is_some() => {
            let challenge: [u8; 16] = auth::random_bytes(16).try_into().unwrap();
            wh.write_all(&challenge).await?;
            wh.flush().await?;
            let mut answer = [0u8; 16];
            reader.read_exact(&mut answer).await?;
            let want = crate::vnc_protocol::vnc_des_with_key(&vnc.unwrap(), &challenge);
            // Constant time: fold every byte in.
            want.iter().zip(answer.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
        }
        _ => false,
    };
    if ok {
        wh.write_all(&[0u8; 4]).await?;
        wh.flush().await?;
        return Ok(());
    }
    if let Some(ip) = peer_ip {
        gate.record_failure(ip);
    }
    // Slow guessing down, then SecurityResult failed + reason (RFB 3.8).
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let why = b"wrong password";
    wh.write_all(&1u32.to_be_bytes()).await?;
    wh.write_all(&(why.len() as u32).to_be_bytes()).await?;
    wh.write_all(why).await?;
    wh.flush().await?;
    bail!("wrong password");
}

/// Notice a viewer that vanished without closing its connection (its Wi-Fi
/// dropped, its laptop slept): TCP probes it after 15 s of silence and gives
/// up about 15 s later. Without this, a dead viewer's reader waits forever,
/// so a button or key it held when it vanished stays down on the host,
/// swallowing every other viewer's clicks.
pub fn keep_alive(stream: &TcpStream) {
    let ka = socket2::TcpKeepalive::new()
        .with_time(std::time::Duration::from_secs(15))
        .with_interval(std::time::Duration::from_secs(3));
    #[cfg(not(windows))]
    let ka = ka.with_retries(5);
    if let Err(e) = socket2::SockRef::from(stream).set_tcp_keepalive(&ka) {
        warn!("couldn't turn on TCP keepalive: {}", e);
    }
}

fn server_pixel_format() -> [u8; 16] {
    // 32bpp, depth 24, little-endian, true-colour, R/G/B max 255,
    // shifts 0/8/16 — i.e. byte0=R, byte1=G, byte2=B. Matches the format the
    // client forces via SetPixelFormat (`PixelFormat::rgbx_le`).
    let mut b = [0u8; 16];
    b[0] = 32; // bits-per-pixel
    b[1] = 24; // depth
    b[2] = 0; // big-endian flag
    b[3] = 1; // true-colour flag
    b[4..6].copy_from_slice(&255u16.to_be_bytes()); // red-max
    b[6..8].copy_from_slice(&255u16.to_be_bytes()); // green-max
    b[8..10].copy_from_slice(&255u16.to_be_bytes()); // blue-max
    b[10] = 0; // red-shift
    b[11] = 8; // green-shift
    b[12] = 16; // blue-shift
    b
}

#[allow(clippy::too_many_arguments)]
async fn handle_client(
    stream: TcpStream,
    surface: Arc<Mutex<Surface>>,
    mut frame_rx: watch::Receiver<u64>,
    input: Arc<dyn InputSink>,
    mut clip_rx: watch::Receiver<String>,
    name: String,
    opts: ServeOpts,
    gate: Arc<Gate>,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    keep_alive(&stream);
    let peer_ip = stream.peer_addr().map(|a| a.ip()).ok();
    let (read_half, mut wh) = stream.into_split();
    let mut reader = BufReader::with_capacity(64 * 1024, read_half);

    // --- ProtocolVersion ---
    wh.write_all(b"RFB 003.008\n").await?;
    wh.flush().await?;
    let mut ver = [0u8; 12];
    reader.read_exact(&mut ver).await?;

    // --- Security: "None" (type 1), or a login when the server has a password ---
    rfb_security(&mut reader, &mut wh, &gate, peer_ip).await?;
    // Counted as watching only once in: a refused login never starts capture.
    let mut viewer = SurfaceViewer::new(&surface);

    // --- ClientInit (shared-desktop flag) ---
    let mut shared = [0u8; 1];
    reader.read_exact(&mut shared).await?;

    // --- ServerInit ---
    let (w, h, init_size_gen) = {
        let s = surface.lock().unwrap();
        let (w, h) = s.dims();
        (w, h, s.size_gen())
    };
    let mut init = Vec::with_capacity(24 + name.len());
    init.extend_from_slice(&w.to_be_bytes());
    init.extend_from_slice(&h.to_be_bytes());
    init.extend_from_slice(&server_pixel_format());
    init.extend_from_slice(&(name.len() as u32).to_be_bytes());
    init.extend_from_slice(name.as_bytes());
    wh.write_all(&init).await?;
    wh.flush().await?;
    info!("vnc handshake complete: {}x{}", w, h);

    // Reader task → writer: each FramebufferUpdateRequest forwards its
    // `incremental` flag. Input events go straight to the sink.
    let (req_tx, mut req_rx) = mpsc::unbounded_channel::<bool>();
    let reader_input = InputClient::new(input.clone());
    let reader_task = tokio::spawn(async move {
        if let Err(e) = client_read_loop(&mut reader, req_tx, reader_input).await {
            warn!("vnc client read loop ended: {}", e);
        }
    });

    // Writer: one FramebufferUpdate per request. `last_size_gen` starts at the
    // size generation announced in ServerInit, so if capture resized the
    // surface between the handshake and the first frame, the first update
    // carries a DesktopSize rect instead of tiles the client would drop.
    let mut acked_seq = 0u64;
    let mut last_size_gen = init_size_gen;
    let mut sends = 0u64;
    // Don't push the host clipboard on connect (would clobber the viewer's);
    // only forward subsequent changes.
    let mut last_clip = clip_rx.borrow().clone();

    loop {
        // A client that stops asking for updates (the desktop client pauses a
        // session's tiles while it shows it as H.264 video) stops counting as
        // a reader, so the capture can skip the CPU copy and diff. Clients that
        // are watching re-ask as soon as an update lands, far inside this.
        let incremental = match tokio::time::timeout(IDLE_VIEWER_AFTER, req_rx.recv()).await {
            Ok(Some(i)) => i,
            Ok(None) => break,
            Err(_) => {
                viewer.set_active(false);
                let next = req_rx.recv().await;
                viewer.set_active(true);
                match next {
                    Some(i) => i,
                    None => break,
                }
            }
        };
        // Forward a host clipboard change as ServerCutText.
        if send_clip_if_changed(&mut wh, &clip_rx, &mut last_clip).await.is_err() {
            break;
        }

        // Block until there is something to send (full updates always send).
        loop {
            let (seq, size_gen) = {
                let s = surface.lock().unwrap();
                (s.seq(), s.size_gen())
            };
            if !incremental || size_gen != last_size_gen || seq != acked_seq {
                break;
            }
            tokio::select! {
                r = frame_rx.changed() => {
                    if r.is_err() { reader_task.abort(); return Ok(()); }
                }
                r = clip_rx.changed() => {
                    if r.is_ok()
                        && send_clip_if_changed(&mut wh, &clip_rx, &mut last_clip).await.is_err()
                    {
                        break;
                    }
                }
            }
        }

        // Copy the tiles to send out of the surface under a BRIEF lock, then
        // release it before doing any (potentially slow) compression — so the
        // capture thread is never starved waiting on the encoder.
        let (snap, new_seq, new_size_gen) = {
            let s = surface.lock().unwrap();
            let from = if incremental { acked_seq } else { 0 };
            let snap = snapshot_update(&s, from, last_size_gen);
            (snap, s.seq(), s.size_gen())
        };
        acked_seq = new_seq;
        last_size_gen = new_size_gen;

        let msg = encode_update(&snap, opts);

        sends += 1;
        if sends <= 3 || sends % 120 == 0 {
            info!(
                "fb update #{}: {} bytes, {} rects ({})",
                sends,
                msg.len(),
                snap.tiles.len(),
                if incremental { "incremental" } else { "full" }
            );
        }

        if wh.write_all(&msg).await.is_err() {
            break;
        }
        if wh.flush().await.is_err() {
            break;
        }
    }

    reader_task.abort();
    Ok(())
}

/// Send the host clipboard as ServerCutText if it changed since `last`.
async fn send_clip_if_changed(
    wh: &mut OwnedWriteHalf,
    clip_rx: &watch::Receiver<String>,
    last: &mut String,
) -> Result<()> {
    let cur = clip_rx.borrow().clone();
    if cur != *last {
        *last = cur.clone();
        if !cur.is_empty() {
            let bytes = cur.as_bytes();
            let mut msg = Vec::with_capacity(8 + bytes.len());
            msg.push(3u8); // ServerCutText
            msg.extend_from_slice(&[0u8; 3]); // padding
            msg.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            msg.extend_from_slice(bytes);
            wh.write_all(&msg).await?;
            wh.flush().await?;
        }
    }
    Ok(())
}

async fn client_read_loop(
    reader: &mut BufReader<OwnedReadHalf>,
    req_tx: mpsc::UnboundedSender<bool>,
    input: InputClient,
) -> Result<()> {
    loop {
        let mut t = [0u8; 1];
        reader.read_exact(&mut t).await?;
        match t[0] {
            0 => {
                // SetPixelFormat: 3 padding + 16 pixel-format bytes.
                let mut b = [0u8; 19];
                reader.read_exact(&mut b).await?;
            }
            2 => {
                // SetEncodings: 1 padding + 2 count + count*4.
                let mut b = [0u8; 3];
                reader.read_exact(&mut b).await?;
                let n = u16::from_be_bytes([b[1], b[2]]) as usize;
                skip_exact(reader, n * 4).await?;
            }
            3 => {
                // FramebufferUpdateRequest: incremental + x + y + w + h.
                let mut b = [0u8; 9];
                reader.read_exact(&mut b).await?;
                let incremental = b[0] != 0;
                if req_tx.send(incremental).is_err() {
                    break;
                }
            }
            4 => {
                // KeyEvent: down + 2 padding + 4 keysym.
                let mut b = [0u8; 7];
                reader.read_exact(&mut b).await?;
                let down = b[0] != 0;
                let keysym = u32::from_be_bytes([b[3], b[4], b[5], b[6]]);
                input.key(down, keysym);
            }
            5 => {
                // PointerEvent: button-mask + x + y.
                let mut b = [0u8; 5];
                reader.read_exact(&mut b).await?;
                let buttons = b[0];
                let x = u16::from_be_bytes([b[1], b[2]]);
                let y = u16::from_be_bytes([b[3], b[4]]);
                input.pointer(buttons, x, y);
            }
            6 => {
                // ClientCutText: 3 padding + 4 length + text → host clipboard.
                let mut b = [0u8; 7];
                reader.read_exact(&mut b).await?;
                let len = u32::from_be_bytes([b[3], b[4], b[5], b[6]]) as usize;
                let mut text = vec![0u8; len.min(1 << 20)];
                reader.read_exact(&mut text).await?;
                if len > text.len() {
                    skip_exact(reader, len - text.len()).await?;
                }
                input.clipboard(String::from_utf8_lossy(&text).to_string());
            }
            other => bail!("unknown client message type: {}", other),
        }
    }
    Ok(())
}

async fn skip_exact(reader: &mut BufReader<OwnedReadHalf>, mut n: usize) -> Result<()> {
    let mut buf = [0u8; 4096];
    while n > 0 {
        let take = n.min(buf.len());
        reader.read_exact(&mut buf[..take]).await?;
        n -= take;
    }
    Ok(())
}

/// One changed tile copied out of the surface: position, size, and its pixels
/// as a tight-packed RGBA buffer (`w * h * 4`, row stride `w * 4`).
pub struct DirtyTile {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    rgba: Vec<u8>,
}

/// Everything needed to encode one `FramebufferUpdate`, copied out of the
/// surface under a brief lock so the (slower) encoding runs lock-free.
pub struct UpdateSnapshot {
    pub width: u16,
    pub height: u16,
    pub send_size: bool,
    tiles: Vec<DirtyTile>,
}

/// Collect (under the surface lock) every tile whose `seq` is greater than
/// `from_seq` — copying its pixels out — plus whether a resize must be
/// announced. Use `from_seq = 0` for a full frame.
pub fn snapshot_update(s: &Surface, from_seq: u64, last_size_gen: u64) -> UpdateSnapshot {
    let send_size = last_size_gen != 0 && last_size_gen != s.size_gen;
    let w = s.width as usize;
    let h = s.height as usize;
    let mut tiles = Vec::new();

    for trow in 0..s.rows {
        let y0 = trow * TILE;
        let th = (y0 + TILE).min(h) - y0;
        // Coalesce consecutive dirty tiles in this row into a single rectangle,
        // so a big change becomes a handful of wide rects (one zlib stream each)
        // instead of dozens of tiny ones — far less per-rect overhead.
        let mut tcol = 0;
        while tcol < s.cols {
            if s.tile_seq[trow * s.cols + tcol] <= from_seq {
                tcol += 1;
                continue;
            }
            let run_start = tcol;
            while tcol < s.cols && s.tile_seq[trow * s.cols + tcol] > from_seq {
                tcol += 1;
            }
            let x0 = run_start * TILE;
            let tw = (tcol * TILE).min(w) - x0;
            let mut rgba = Vec::with_capacity(tw * th * 4);
            for row in 0..th {
                let start = ((y0 + row) * w + x0) * 4;
                rgba.extend_from_slice(&s.rgba[start..start + tw * 4]);
            }
            tiles.push(DirtyTile {
                x: x0 as u16,
                y: y0 as u16,
                w: tw as u16,
                h: th as u16,
                rgba,
            });
        }
    }

    UpdateSnapshot {
        width: s.width,
        height: s.height,
        send_size,
        tiles,
    }
}

/// Encode a snapshot into one `FramebufferUpdate` message. Runs WITHOUT the
/// surface lock held.
fn encode_update(snap: &UpdateSnapshot, opts: ServeOpts) -> Vec<u8> {
    let mut rects: Vec<u8> = Vec::new();
    let mut count: u16 = 0;

    // Announce a resize before any pixel rects.
    if snap.send_size {
        push_rect_header(&mut rects, 0, 0, snap.width, snap.height, ENC_DESKTOP_SIZE);
        count = count.saturating_add(1);
    }

    for t in &snap.tiles {
        encode_tile(&mut rects, t, opts);
        count = count.saturating_add(1);
    }

    let mut out = Vec::with_capacity(rects.len() + 4);
    out.push(0u8); // FramebufferUpdate
    out.push(0u8); // padding
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&rects);
    out
}

fn push_rect_header(out: &mut Vec<u8>, x: u16, y: u16, w: u16, h: u16, enc: i32) {
    out.extend_from_slice(&x.to_be_bytes());
    out.extend_from_slice(&y.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&enc.to_be_bytes());
}

/// Append one web tile: [u8 kind][u16 x][u16 y][u16 w][u16 h][u32 len][data] (LE).
fn push_web_tile(body: &mut Vec<u8>, kind: u8, x: u16, y: u16, w: u16, h: u16, data: &[u8]) {
    body.push(kind);
    body.extend_from_slice(&x.to_le_bytes());
    body.extend_from_slice(&y.to_le_bytes());
    body.extend_from_slice(&w.to_le_bytes());
    body.extend_from_slice(&h.to_le_bytes());
    body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    body.extend_from_slice(data);
}

/// Encode a snapshot as the browser-friendly tile batch the JS decoder reads:
///   [u32 count] then per tile via [`push_web_tile`]. Kinds match `TILE_*`.
pub fn encode_web_update(snap: &UpdateSnapshot, opts: ServeOpts) -> Vec<u8> {
    use crate::vnc_protocol::{TILE_DESKTOP, TILE_FILL, TILE_JPEG, TILE_RGB24, TILE_ZLIB_RGB};

    let mut body: Vec<u8> = Vec::new();
    let mut count: u32 = 0;

    if snap.send_size {
        push_web_tile(&mut body, TILE_DESKTOP, 0, 0, snap.width, snap.height, &[]);
        count += 1;
    }

    for t in &snap.tiles {
        let (fr, fg, fb) = (t.rgba[0], t.rgba[1], t.rgba[2]);
        let mut solid = true;
        let mut rgb = Vec::with_capacity((t.rgba.len() / 4) * 3);
        for px in t.rgba.chunks_exact(4) {
            if solid && (px[0] != fr || px[1] != fg || px[2] != fb) {
                solid = false;
            }
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }

        let area = t.w as usize * t.h as usize;
        let quality = jpeg_quality(opts);
        let use_jpeg = !opts.raw && quality.is_some() && area >= JPEG_MIN_AREA;

        if solid {
            push_web_tile(&mut body, TILE_FILL, t.x, t.y, t.w, t.h, &[fr, fg, fb]);
        } else if use_jpeg {
            let q = quality.unwrap();
            match encode_jpeg(&rgb, t.w, t.h, q) {
                Some(jbuf) => push_web_tile(&mut body, TILE_JPEG, t.x, t.y, t.w, t.h, &jbuf),
                None => push_web_tile(&mut body, TILE_RGB24, t.x, t.y, t.w, t.h, &rgb),
            }
        } else if rgb.len() < TIGHT_MIN_TO_COMPRESS {
            push_web_tile(&mut body, TILE_RGB24, t.x, t.y, t.w, t.h, &rgb);
        } else {
            let mut enc =
                ZlibEncoder::new(Vec::with_capacity(rgb.len() / 2 + 16), Compression::fast());
            let z = if enc.write_all(&rgb).is_ok() {
                enc.finish().ok()
            } else {
                None
            };
            match z {
                Some(z) => push_web_tile(&mut body, TILE_ZLIB_RGB, t.x, t.y, t.w, t.h, &z),
                None => push_web_tile(&mut body, TILE_RGB24, t.x, t.y, t.w, t.h, &rgb),
            }
        }
        count += 1;
    }

    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Tight's 1–3 byte compact length, matching `read_compact_len` in the decoder.
fn push_compact_len(out: &mut Vec<u8>, mut len: usize) {
    let mut b0 = (len & 0x7f) as u8;
    len >>= 7;
    if len > 0 {
        b0 |= 0x80;
    }
    out.push(b0);
    if len > 0 {
        let mut b1 = (len & 0x7f) as u8;
        len >>= 7;
        if len > 0 {
            b1 |= 0x80;
        }
        out.push(b1);
        if len > 0 {
            out.push((len & 0xff) as u8);
        }
    }
}

/// Encode one rectangle, choosing the best Tight sub-encoding for it:
/// solid → fill, rich + JPEG enabled → JPEG, otherwise lossless zlib. Raw mode
/// overrides everything.
fn encode_tile(out: &mut Vec<u8>, t: &DirtyTile, opts: ServeOpts) {
    if opts.raw {
        // Raw: the tile is already tight-packed RGBA (alpha 255) = the RGBX the
        // client reads.
        push_rect_header(out, t.x, t.y, t.w, t.h, ENC_RAW);
        out.extend_from_slice(&t.rgba);
        return;
    }

    // Build 3-byte (R,G,B) TPIXELs and detect a solid tile.
    let (fr, fg, fb) = (t.rgba[0], t.rgba[1], t.rgba[2]);
    let mut solid = true;
    let mut rgb = Vec::with_capacity((t.rgba.len() / 4) * 3);
    for px in t.rgba.chunks_exact(4) {
        if solid && (px[0] != fr || px[1] != fg || px[2] != fb) {
            solid = false;
        }
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }

    push_rect_header(out, t.x, t.y, t.w, t.h, ENC_TIGHT);

    if solid {
        // Tight "fill": control byte 0x80 (comp nibble = 0x08), then 1 TPIXEL.
        out.push(0x80);
        out.push(fr);
        out.push(fg);
        out.push(fb);
        return;
    }

    // JPEG for rich, reasonably large rectangles — the path to video framerates.
    let area = t.w as usize * t.h as usize;
    if let Some(quality) = jpeg_quality(opts) {
        if area >= JPEG_MIN_AREA {
            if let Some(jbuf) = encode_jpeg(&rgb, t.w, t.h, quality) {
                // Tight "JPEG": control byte 0x90 (comp nibble = 0x09), then a
                // compact length and the JFIF stream.
                out.push(0x90);
                push_compact_len(out, jbuf.len());
                out.extend_from_slice(&jbuf);
                return;
            }
            // Encoding failed — fall through to lossless zlib.
        }
    }

    if rgb.len() < TIGHT_MIN_TO_COMPRESS {
        // Control byte 0x00: basic, stream 0, copy filter, no reset. Sent
        // verbatim — no length prefix and NOT through zlib.
        out.push(0x00);
        out.extend_from_slice(&rgb);
        return;
    }

    // Control byte 0x01: basic / stream 0 / copy filter, plus the low-nibble
    // bit-0 "reset stream 0" flag. Each tile is an INDEPENDENT, complete zlib
    // stream (the client drops & recreates its stream on the reset bit), so
    // there is no fragile cross-rectangle stream state — and `ZlibEncoder`
    // cannot hang the way a hand-rolled flush loop could.
    out.push(0x01);
    let mut enc = ZlibEncoder::new(Vec::with_capacity(rgb.len() / 2 + 16), Compression::fast());
    enc.write_all(&rgb).expect("zlib write to Vec is infallible");
    let z = enc.finish().expect("zlib finish to Vec is infallible");
    push_compact_len(out, z.len());
    out.extend_from_slice(&z);
}

#[cfg(test)]
mod surface_tests {
    use super::*;

    #[test]
    fn changes_since_counts_the_tiles_that_changed() {
        let mut s = Surface::new(256, 128); // 4 x 2 tiles
        let before = s.seq();
        let mut px = vec![0u8; 256 * 128 * 4];
        px[(70 * 256 + 130) * 4] = 255; // one pixel, in tile (2, 1)
        assert!(s.update_bgra(&px, 256 * 4, 256, 128));
        assert_eq!(s.changes_since(before, None), (1, Some((128, 64, 64, 64))));
        assert_eq!(s.changes_since(before, Some((0, 0, 64, 64))).0, 0);
        assert_eq!(s.changes_since(s.seq(), None).0, 0);
    }

    /// The word-at-a-time diff and copy match a plain per-byte reading: every
    /// changed tile, and only those, is re-stamped and holds the new colours.
    #[test]
    fn update_matches_a_per_byte_reference() {
        let (w, h, stride) = (200usize, 130usize, 208 * 4); // ragged edge tiles, padded rows
        let mut seed = 0x1234_5678u32;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut a = vec![0u8; stride * h];
        a.iter_mut().for_each(|b| *b = rand() as u8);
        let mut s = Surface::new(w as u16, h as u16);
        s.update_bgra(&a, stride, w as u16, h as u16);

        let mut b = a.clone();
        let edits = [(5, 3), (199, 129), (64, 64), (130, 70)];
        for (x, y) in edits {
            b[y * stride + x * 4 + 1] ^= 0x40; // green
        }
        b[10 * stride + 10 * 4 + 3] ^= 0xff; // alpha only: not a change
        let before = s.seq();
        assert!(s.update_bgra(&b, stride, w as u16, h as u16));
        let (cols, _) = (s.cols, s.rows);
        for (x, y) in edits {
            assert!(s.tile_seq[(y / TILE) * cols + x / TILE] > before, "tile at {x},{y}");
        }
        assert_eq!(s.changes_since(before, None).0, edits.len());
        for y in 0..h {
            for x in 0..w {
                let (si, di) = (y * stride + x * 4, (y * w + x) * 4);
                assert_eq!(&s.rgba[di..di + 3], &[b[si + 2], b[si + 1], b[si]], "{x},{y}");
            }
        }
    }
}
