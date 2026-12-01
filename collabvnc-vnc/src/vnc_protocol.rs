//! Low-level VNC RFB protocol implementation
//!
//! Handles the VNC handshake, framebuffer updates, and input events over a
//! raw TCP stream.
//!
//! Performance model (borrowed from TightVNC/TurboVNC viewers):
//! - Exactly ONE outstanding incremental FramebufferUpdateRequest at a time,
//!   pipelined: the next request is written as soon as an update header
//!   arrives, so the server prepares the next frame while we decode.
//! - Tight encoding (7) with the four persistent zlib streams required by the
//!   spec, plus CopyRect and Raw fallback.
//! - The decoded framebuffer lives in a `SharedFramebuffer` guarded by a
//!   plain mutex. No per-frame channel sends, no per-frame clones. Dirty
//!   rectangles are accumulated so consumers can fetch only changed pixels.
//! - Input events are coalesced (consecutive pointer moves collapse into the
//!   newest position) and never trigger full-screen refreshes. They're written
//!   by a task of their own, so a click goes out at once, not after the
//!   framebuffer update being read (or decoded) at the time.

use anyhow::{bail, Result};
use flate2::{Decompress, FlushDecompress, Status};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

// RFB encodings we support, in order of preference.
const ENC_TIGHT: i32 = 7;
const ENC_COPYRECT: i32 = 1;
const ENC_RAW: i32 = 0;
const ENC_LAST_RECT: i32 = -224;
const ENC_CURSOR: i32 = -239;
const ENC_DESKTOP_SIZE: i32 = -223;
/// Tight compression level 2 pseudo-encoding (-256 + level).
const ENC_COMPRESS_LEVEL_2: i32 = -254;

/// VNC pixel format
#[derive(Debug, Clone, Copy)]
pub struct PixelFormat {
    pub bits_per_pixel: u8,
    pub depth: u8,
    pub big_endian: bool,
    pub true_color: bool,
    pub red_max: u16,
    pub green_max: u16,
    pub blue_max: u16,
    pub red_shift: u8,
    pub green_shift: u8,
    pub blue_shift: u8,
}

impl PixelFormat {
    /// The format we force via SetPixelFormat: 32bpp little-endian with
    /// R in byte 0, G in byte 1, B in byte 2. Raw rects then convert to
    /// canvas RGBA with a straight copy, and Tight uses 3-byte TPIXELs.
    pub fn rgbx_le() -> Self {
        Self {
            bits_per_pixel: 32,
            depth: 24,
            big_endian: false,
            true_color: true,
            red_max: 255,
            green_max: 255,
            blue_max: 255,
            red_shift: 0,
            green_shift: 8,
            blue_shift: 16,
        }
    }

    pub fn parse(data: &[u8]) -> Self {
        Self {
            bits_per_pixel: data[0],
            depth: data[1],
            big_endian: data[2] != 0,
            true_color: data[3] != 0,
            red_max: u16::from_be_bytes([data[4], data[5]]),
            green_max: u16::from_be_bytes([data[6], data[7]]),
            blue_max: u16::from_be_bytes([data[8], data[9]]),
            red_shift: data[10],
            green_shift: data[11],
            blue_shift: data[12],
        }
    }

    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.bits_per_pixel;
        b[1] = self.depth;
        b[2] = self.big_endian as u8;
        b[3] = self.true_color as u8;
        b[4..6].copy_from_slice(&self.red_max.to_be_bytes());
        b[6..8].copy_from_slice(&self.green_max.to_be_bytes());
        b[8..10].copy_from_slice(&self.blue_max.to_be_bytes());
        b[10] = self.red_shift;
        b[11] = self.green_shift;
        b[12] = self.blue_shift;
        b
    }
}

/// Server init message
#[derive(Debug, Clone)]
pub struct ServerInit {
    pub width: u16,
    pub height: u16,
    pub pixel_format: PixelFormat,
    pub name: String,
}

/// VNC client configuration
#[derive(Debug, Clone)]
pub struct VncClientConfig {
    pub host: String,
    pub port: u16,
    pub display: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub frame_rate: u32,
}

impl Default for VncClientConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 5900,
            display: ":0".to_string(),
            username: None,
            password: None,
            frame_rate: 30,
        }
    }
}

/// Connection state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VncState {
    Disconnected,
    Connecting,
    Connected,
    Error,
}

/// Input events forwarded from the UI to the VNC server.
#[derive(Debug, Clone)]
pub enum InputEvent {
    Pointer { buttons: u8, x: u16, y: u16 },
    Key { down: bool, keysym: u32 },
    /// Local clipboard text → ClientCutText (paste local into remote).
    CutText(String),
}

/// A dirty rectangle in framebuffer coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub fn union(a: Option<Rect>, b: Rect) -> Rect {
        match a {
            None => b,
            Some(a) => {
                let x1 = a.x.min(b.x);
                let y1 = a.y.min(b.y);
                let x2 = (a.x as u32 + a.w as u32).max(b.x as u32 + b.w as u32);
                let y2 = (a.y as u32 + a.h as u32).max(b.y as u32 + b.h as u32);
                Rect {
                    x: x1,
                    y: y1,
                    w: (x2 - x1 as u32).min(u16::MAX as u32) as u16,
                    h: (y2 - y1 as u32).min(u16::MAX as u32) as u16,
                }
            }
        }
    }
}

/// Decoded framebuffer state shared between the protocol loop and consumers.
#[derive(Debug)]
pub struct FbState {
    /// Monotonically increasing update counter (0 = nothing decoded yet).
    pub frame_number: u64,
    pub width: u16,
    pub height: u16,
    /// RGBA8888 pixel data, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
    /// Union of all rects changed since the consumer last fetched.
    pub dirty: Option<Rect>,
    /// Frame number at the time of the last consumer fetch.
    pub last_consumed: u64,
}

/// Thread-safe shared framebuffer.
#[derive(Debug)]
pub struct SharedFramebuffer {
    pub state: Mutex<FbState>,
}

impl SharedFramebuffer {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            state: Mutex::new(FbState {
                frame_number: 0,
                width,
                height,
                pixels: vec![0u8; width as usize * height as usize * 4],
                dirty: None,
                last_consumed: 0,
            }),
        }
    }
}

/// Persistent zlib streams for Tight decoding (the spec requires four
/// streams whose dictionaries survive across rectangles and updates).
struct TightStreams {
    streams: [Option<Decompress>; 4],
}

impl TightStreams {
    fn new() -> Self {
        Self {
            streams: [None, None, None, None],
        }
    }

    fn reset(&mut self, id: usize) {
        self.streams[id] = None;
    }

    fn inflate(&mut self, id: usize, input: &[u8], out: &mut [u8]) -> Result<()> {
        let dec = self.streams[id].get_or_insert_with(|| Decompress::new(true));
        let mut in_off = 0usize;
        let mut out_off = 0usize;
        // Feed ALL input even after `out` is filled: trailing bytes (e.g.
        // sync-flush markers) belong to the persistent stream state and
        // must pass through the decompressor or later rects will corrupt.
        let mut sink = [0u8; 256];
        loop {
            let done_in = in_off >= input.len();
            let done_out = out_off >= out.len();
            if done_in && done_out {
                break;
            }
            let before_in = dec.total_in();
            let before_out = dec.total_out();
            let flush = if done_in {
                FlushDecompress::Sync
            } else {
                FlushDecompress::None
            };
            let status = if done_out {
                dec.decompress(&input[in_off..], &mut sink, flush)
            } else {
                dec.decompress(&input[in_off..], &mut out[out_off..], flush)
            }
            .map_err(|e| anyhow::anyhow!("tight zlib: {}", e))?;
            let consumed = (dec.total_in() - before_in) as usize;
            let produced = (dec.total_out() - before_out) as usize;
            in_off += consumed;
            if !done_out {
                out_off += produced;
            }
            if matches!(status, Status::StreamEnd) {
                break;
            }
            if consumed == 0 && produced == 0 {
                break; // no progress — avoid spinning
            }
        }
        if out_off < out.len() {
            bail!("tight zlib: short output ({}/{} bytes)", out_off, out.len());
        }
        Ok(())
    }
}

/// Reusable scratch buffers for the decode loop (avoids per-rect allocs).
struct Scratch {
    net: Vec<u8>,
    decoded: Vec<u8>,
    rgba: Vec<u8>,
}

impl Scratch {
    fn new() -> Self {
        Self {
            net: Vec::new(),
            decoded: Vec::new(),
            rgba: Vec::new(),
        }
    }
}

// ---- Browser-side decode passthrough ----
// When a `TileQueue` is attached, the protocol loop forwards COMPRESSED tiles
// instead of decoding them, so the webview can decode (createImageBitmap /
// DecompressionStream) and composite on the GPU. Only safe for our own server's
// encoding subset (fill / JPEG / independent-zlib copy); a general TightVNC
// server keeps the in-Rust decode path.

/// Tile kinds carried to the webview.
pub const TILE_FILL: u8 = 0; // data = 3 bytes RGB
pub const TILE_JPEG: u8 = 1; // data = JFIF bytes
pub const TILE_ZLIB_RGB: u8 = 2; // data = zlib(deflate) of w*h*3 RGB
pub const TILE_RAW_RGBA: u8 = 3; // data = w*h*4 RGBA
pub const TILE_DESKTOP: u8 = 4; // no data; w,h = new size
pub const TILE_RGB24: u8 = 5; // data = w*h*3 raw RGB (uncompressed)
pub const TILE_COPYRECT: u8 = 6; // data = 4 bytes: src x,y (BE u16)

/// One compressed tile destined for the webview decoder.
pub struct TileMsg {
    pub kind: u8,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub data: Vec<u8>,
}

/// Shared queue drained by the `frame://tiles` transport.
pub type TileQueue = Mutex<Vec<TileMsg>>;

/// VNC protocol handler — manages one TCP connection to a VNC server
pub struct VncProtocol {
    reader: Option<BufReader<OwnedReadHalf>>,
    writer: Option<OwnedWriteHalf>,
    config: VncClientConfig,
    state: VncState,
    server_init: Option<ServerInit>,
    framebuffer: Option<Arc<SharedFramebuffer>>,
    input_rx: Option<mpsc::UnboundedReceiver<InputEvent>>,
    tile_queue: Option<Arc<TileQueue>>,
    pause_rx: Option<watch::Receiver<bool>>,
    clip_tx: Option<mpsc::UnboundedSender<String>>,
    running: bool,
}

impl VncProtocol {
    pub fn new(config: VncClientConfig) -> Self {
        Self {
            reader: None,
            writer: None,
            config,
            state: VncState::Disconnected,
            server_init: None,
            framebuffer: None,
            input_rx: None,
            tile_queue: None,
            pause_rx: None,
            clip_tx: None,
            running: false,
        }
    }

    /// Enable browser-side decode: forward compressed tiles into `queue`
    /// instead of decoding them in Rust.
    pub fn set_tile_queue(&mut self, queue: Arc<TileQueue>) {
        self.tile_queue = Some(queue);
    }

    /// Pause and resume screen updates. While the value is true the loop stops
    /// asking the server for updates, so nothing is sent or queued; when it
    /// turns false the next request is a full (non-incremental) one, so
    /// whatever the queue's reader missed is repainted. For browser-side decode,
    /// whose tiles pile up (and the oldest are dropped) while nothing drains them.
    pub fn set_pause_channel(&mut self, rx: watch::Receiver<bool>) {
        self.pause_rx = Some(rx);
    }

    /// Where to deliver clipboard text received from the server (ServerCutText).
    pub fn set_clipboard_sink(&mut self, tx: mpsc::UnboundedSender<String>) {
        self.clip_tx = Some(tx);
    }

    /// Desktop name from ServerInit (used to detect our own server).
    pub fn server_name(&self) -> Option<String> {
        self.server_init.as_ref().map(|s| s.name.clone())
    }

    /// Shared framebuffer (available after `connect`).
    pub fn framebuffer(&self) -> Option<Arc<SharedFramebuffer>> {
        self.framebuffer.clone()
    }

    /// Set the input event channel (mouse/keyboard from the user)
    pub fn set_input_channel(&mut self, rx: mpsc::UnboundedReceiver<InputEvent>) {
        self.input_rx = Some(rx);
    }

    /// Connect to the VNC server and perform the RFB handshake
    pub async fn connect(&mut self) -> Result<()> {
        self.state = VncState::Connecting;
        info!(
            "Connecting to VNC server at {}:{}",
            self.config.host, self.config.port
        );

        let addr = format!("{}:{}", self.config.host, self.config.port);

        // On Windows with Tauri's tokio runtime, TcpStream::connect can hang.
        // Use std::thread::spawn + std::net::TcpStream::connect_timeout instead.
        let addr_clone = addr.clone();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<std::io::Result<std::net::TcpStream>>();
        std::thread::spawn(move || {
            use std::net::{TcpStream as StdTcp, ToSocketAddrs};
            use std::time::Duration;
            let resolved = addr_clone
                .to_socket_addrs()
                .ok()
                .and_then(|mut a| a.next());
            let result = match resolved {
                Some(sock_addr) => StdTcp::connect_timeout(&sock_addr, Duration::from_secs(5)),
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    format!("could not resolve {}", addr_clone),
                )),
            };
            let _ = tx.send(result);
        });
        let std_stream = tokio::time::timeout(tokio::time::Duration::from_secs(6), &mut rx)
            .await
            .map_err(|_| {
                anyhow::anyhow!("TCP connect timeout ({}:{})", self.config.host, self.config.port)
            })?
            .map_err(|_| anyhow::anyhow!("TCP connect channel closed"))?
            .map_err(|e| anyhow::anyhow!("TCP connect failed: {}", e))?;

        std_stream.set_nodelay(true).ok();
        std_stream.set_nonblocking(true)?;
        let stream = tokio::net::TcpStream::from_std(std_stream)?;

        let (read_half, mut writer) = stream.into_split();
        let mut reader = BufReader::with_capacity(256 * 1024, read_half);

        // --- RFB protocol version handshake ---
        let mut protocol_buf = [0u8; 12];
        reader.read_exact(&mut protocol_buf).await?;
        let version_str = String::from_utf8_lossy(&protocol_buf);
        info!("VNC server version: {}", version_str.trim());

        writer.write_all(b"RFB 003.008\n").await?;
        writer.flush().await?;

        // --- Security handshake ---
        let mut sec_count = [0u8; 1];
        reader.read_exact(&mut sec_count).await?;
        if sec_count[0] == 0 {
            // Connection failed; reason string follows
            let mut len_buf = [0u8; 4];
            reader.read_exact(&mut len_buf).await?;
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut reason = vec![0u8; len.min(1024)];
            reader.read_exact(&mut reason).await?;
            bail!(
                "Server refused connection: {}",
                String::from_utf8_lossy(&reason)
            );
        }

        let mut sec_types = vec![0u8; sec_count[0] as usize];
        reader.read_exact(&mut sec_types).await?;

        let password = self.config.password.clone().filter(|p| !p.is_empty());
        let ours = collabvnc_core::auth::RFB_SECURITY_TYPE;
        let chosen_type = if password.is_some() && sec_types.contains(&ours) {
            ours
        } else if sec_types.contains(&1) {
            1u8
        } else if !sec_types.contains(&ours) && !sec_types.contains(&2) {
            bail!("No supported security type (types available: {:?})", sec_types);
        } else if password.is_none() {
            bail!("this server needs a password");
        } else {
            2u8
        };

        writer.write_all(&[chosen_type]).await?;
        writer.flush().await?;

        if chosen_type == ours {
            // CollabVNC's login: [u8 salt length][salt][u32 rounds][16-byte
            // challenge], answered with a 32-byte proof.
            let mut n = [0u8; 1];
            reader.read_exact(&mut n).await?;
            let mut salt = vec![0u8; n[0] as usize];
            reader.read_exact(&mut salt).await?;
            let mut rounds = [0u8; 4];
            reader.read_exact(&mut rounds).await?;
            let rounds = u32::from_be_bytes(rounds);
            if rounds == 0 || rounds > collabvnc_core::auth::MAX_ITERATIONS {
                bail!("server asked for {} key rounds", rounds);
            }
            let mut challenge = [0u8; 16];
            reader.read_exact(&mut challenge).await?;
            let pw = password.clone().unwrap_or_default();
            let key = tokio::task::spawn_blocking(move || {
                collabvnc_core::auth::derive_key(&pw, &salt, rounds)
            })
            .await?;
            writer
                .write_all(&collabvnc_core::auth::proof(&key, &challenge))
                .await?;
            writer.flush().await?;
        } else if chosen_type == 2 {
            // VNC authentication: DES challenge/response
            let mut challenge = [0u8; 16];
            reader.read_exact(&mut challenge).await?;
            let password = self.config.password.clone().unwrap_or_default();
            let response = vnc_des_response(&password, &challenge);
            writer.write_all(&response).await?;
            writer.flush().await?;
        }

        // Security result (RFB 3.8 sends it for type None too)
        let mut sec_result = [0u8; 4];
        reader.read_exact(&mut sec_result).await?;
        let result = u32::from_be_bytes(sec_result);
        if result != 0 {
            // RFB 3.8 follows a failure with the reason.
            let mut len_buf = [0u8; 4];
            let reason = match reader.read_exact(&mut len_buf).await {
                Ok(_) => {
                    let len = u32::from_be_bytes(len_buf) as usize;
                    let mut reason = vec![0u8; len.min(1024)];
                    let _ = reader.read_exact(&mut reason).await;
                    String::from_utf8_lossy(&reason).to_string()
                }
                Err(_) => String::new(),
            };
            if reason.is_empty() {
                bail!("VNC authentication failed");
            }
            bail!("{}", reason);
        }

        // --- Client init (shared = 1) ---
        writer.write_all(&[1u8]).await?;
        writer.flush().await?;

        // --- Server init ---
        let mut init_buf = [0u8; 24];
        reader.read_exact(&mut init_buf).await?;
        let width = u16::from_be_bytes([init_buf[0], init_buf[1]]);
        let height = u16::from_be_bytes([init_buf[2], init_buf[3]]);
        let pixel_format = PixelFormat::parse(&init_buf[4..20]);
        let name_len = u32::from_be_bytes([init_buf[20], init_buf[21], init_buf[22], init_buf[23]])
            as usize;
        let mut name_buf = vec![0u8; name_len.min(4096)];
        if name_len > 0 {
            reader.read_exact(&mut name_buf).await?;
        }
        let desktop_name = String::from_utf8_lossy(&name_buf).to_string();

        info!(
            "VNC server init: {}x{} bpp={} desktop='{}'",
            width, height, pixel_format.bits_per_pixel, desktop_name
        );

        self.server_init = Some(ServerInit {
            width,
            height,
            pixel_format,
            name: desktop_name,
        });

        // --- SetPixelFormat: force 32bpp RGBX little-endian ---
        let pf = PixelFormat::rgbx_le();
        let mut spf = Vec::with_capacity(20);
        spf.push(0u8); // SetPixelFormat
        spf.extend_from_slice(&[0u8; 3]); // padding
        spf.extend_from_slice(&pf.to_bytes());
        writer.write_all(&spf).await?;

        // --- SetEncodings ---
        let encodings: [i32; 7] = [
            ENC_TIGHT,
            ENC_COPYRECT,
            ENC_RAW,
            ENC_LAST_RECT,
            ENC_CURSOR,
            ENC_DESKTOP_SIZE,
            ENC_COMPRESS_LEVEL_2,
        ];
        let mut set_enc = Vec::with_capacity(4 + 4 * encodings.len());
        set_enc.push(2u8); // SetEncodings
        set_enc.push(0u8); // padding
        set_enc.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
        for &enc in &encodings {
            set_enc.extend_from_slice(&enc.to_be_bytes());
        }
        writer.write_all(&set_enc).await?;
        writer.flush().await?;

        self.framebuffer = Some(Arc::new(SharedFramebuffer::new(width, height)));
        self.reader = Some(reader);
        self.writer = Some(writer);
        self.state = VncState::Connected;
        Ok(())
    }

    /// Run the framebuffer update loop until disconnect/error.
    pub async fn start(&mut self) -> Result<()> {
        if self.running {
            return Ok(());
        }
        self.running = true;

        let server_init = self
            .server_init
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Not connected"))?;
        let (mut width, mut height) = (server_init.width, server_init.height);
        let fb = self
            .framebuffer
            .clone()
            .ok_or_else(|| anyhow::anyhow!("No framebuffer"))?;
        let mut reader = self
            .reader
            .take()
            .ok_or_else(|| anyhow::anyhow!("Not connected"))?;
        let writer = self
            .writer
            .take()
            .ok_or_else(|| anyhow::anyhow!("Not connected"))?;
        // Shared by this loop (update requests) and the input task; each
        // message is written whole under the lock, so they never interleave.
        let writer = Arc::new(tokio::sync::Mutex::new(writer));
        // Input goes out as it comes, whatever the loop is busy with. The task
        // ends when the UI hangs up (the session is dropped) or the socket
        // fails, and that ends the loop too.
        let mut input_task = self.input_rx.take().map(|mut rx| {
            let writer = writer.clone();
            AbortOnDrop(tokio::spawn(async move {
                while let Some(first) = rx.recv().await {
                    // Coalesce all queued input into one write.
                    let mut events = vec![first];
                    while let Ok(e) = rx.try_recv() {
                        events.push(e);
                    }
                    let buf = encode_input_events(&events);
                    let mut w = writer.lock().await;
                    if w.write_all(&buf).await.is_err() {
                        break;
                    }
                    let _ = w.flush().await;
                }
            }))
        });
        let mut pause_rx = self.pause_rx.take();
        let tile_queue = self.tile_queue.clone();
        let clip_tx = self.clip_tx.clone();

        info!("Starting framebuffer loop: {}x{}", width, height);

        let mut tight = TightStreams::new();
        let mut scratch = Scratch::new();

        // First request is non-incremental (full frame); every subsequent
        // request is incremental. Exactly one request is outstanding at any
        // time, pipelined before decode (TurboVNC-style) — none while paused.
        send_update_request(&mut *writer.lock().await, 0, 0, width, height, false).await?;
        let mut outstanding = true;
        let mut paused = false;
        let mut want_full = false;

        loop {
            let mut msg_type = [0u8; 1];

            tokio::select! {
                result = reader.read_exact(&mut msg_type) => {
                    if let Err(e) = result {
                        warn!("VNC read error: {}", e);
                        break;
                    }
                }
                _ = finished(&mut input_task) => {
                    // UI hung up (or the socket failed) — stop the loop.
                    break;
                }
                r = changed(&mut pause_rx) => {
                    match r {
                        Some(now) if now != paused => {
                            paused = now;
                            if !paused {
                                // Resume with a full frame: now if nothing is
                                // in flight, else as the next request.
                                if outstanding {
                                    want_full = true;
                                } else {
                                    send_update_request(&mut *writer.lock().await, 0, 0, width, height, false).await?;
                                    outstanding = true;
                                }
                            }
                        }
                        Some(_) => {}
                        None => pause_rx = None, // sender gone: never paused again
                    }
                    continue;
                }
            }

            match msg_type[0] {
                0 => {
                    // FramebufferUpdate. Pipeline the next (incremental)
                    // request immediately so the server works while we decode.
                    outstanding = false;
                    if !paused {
                        let incremental = !std::mem::take(&mut want_full);
                        send_update_request(&mut *writer.lock().await, 0, 0, width, height, incremental).await?;
                        outstanding = true;
                    }

                    if let Err(e) = handle_framebuffer_update(
                        &mut reader,
                        &fb,
                        &mut width,
                        &mut height,
                        &mut tight,
                        &mut scratch,
                        tile_queue.as_ref(),
                    )
                    .await
                    {
                        warn!("Framebuffer update error: {}", e);
                        break;
                    }
                }
                1 => {
                    // SetColourMapEntries — skip
                    let mut buf = [0u8; 5];
                    reader.read_exact(&mut buf).await?;
                    let count = u16::from_be_bytes([buf[3], buf[4]]) as usize;
                    skip_exact(&mut reader, count * 6).await?;
                }
                2 => { /* Bell */ }
                3 => {
                    // ServerCutText — remote clipboard → deliver to the sink.
                    let mut buf = [0u8; 7];
                    reader.read_exact(&mut buf).await?;
                    let len = u32::from_be_bytes([buf[3], buf[4], buf[5], buf[6]]) as usize;
                    let mut text = vec![0u8; len.min(1 << 20)];
                    reader.read_exact(&mut text).await?;
                    if len > text.len() {
                        skip_exact(&mut reader, len - text.len()).await?;
                    }
                    if let Some(tx) = &clip_tx {
                        let _ = tx.send(String::from_utf8_lossy(&text).to_string());
                    }
                }
                other => {
                    warn!("Unknown server message type: {}", other);
                }
            }

            if !self.running {
                break;
            }
        }

        self.running = false;
        Ok(())
    }

    pub fn stop(&mut self) {
        self.running = false;
    }

    pub async fn disconnect(&mut self) -> Result<()> {
        self.running = false;
        self.reader = None;
        self.writer = None;
        self.state = VncState::Disconnected;
        info!("Disconnected from VNC server");
        Ok(())
    }

    pub fn server_init(&self) -> Option<ServerInit> {
        self.server_init.clone()
    }

    pub fn state(&self) -> VncState {
        self.state
    }
}

/// Encode a batch of input events into RFB wire format, coalescing
/// consecutive pointer events that share the same button mask.
fn encode_input_events(events: &[InputEvent]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(events.len() * 8);
    let mut pending_ptr: Option<(u8, u16, u16)> = None;

    let flush_ptr = |buf: &mut Vec<u8>, p: &mut Option<(u8, u16, u16)>| {
        if let Some((b, x, y)) = p.take() {
            buf.push(5u8); // PointerEvent
            buf.push(b);
            buf.extend_from_slice(&x.to_be_bytes());
            buf.extend_from_slice(&y.to_be_bytes());
        }
    };

    for ev in events {
        match ev {
            InputEvent::Pointer { buttons, x, y } => match pending_ptr {
                Some((pb, _, _)) if pb == *buttons => {
                    // Same button state — keep only the newest position.
                    pending_ptr = Some((*buttons, *x, *y));
                }
                _ => {
                    flush_ptr(&mut buf, &mut pending_ptr);
                    pending_ptr = Some((*buttons, *x, *y));
                }
            },
            InputEvent::Key { down, keysym } => {
                flush_ptr(&mut buf, &mut pending_ptr);
                buf.push(4u8); // KeyEvent
                buf.push(*down as u8);
                buf.extend_from_slice(&[0u8; 2]); // padding
                buf.extend_from_slice(&keysym.to_be_bytes());
            }
            InputEvent::CutText(text) => {
                flush_ptr(&mut buf, &mut pending_ptr);
                let bytes = text.as_bytes();
                buf.push(6u8); // ClientCutText
                buf.extend_from_slice(&[0u8; 3]); // padding
                buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                buf.extend_from_slice(bytes);
            }
        }
    }
    flush_ptr(&mut buf, &mut pending_ptr);
    buf
}

/// A task that's stopped when the loop that started it returns, however it
/// returns.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Resolves when the input task ends; never without one.
async fn finished(task: &mut Option<AbortOnDrop>) {
    match task {
        Some(t) => {
            let _ = (&mut t.0).await;
        }
        None => std::future::pending().await,
    }
}

/// The pause channel's next value; never resolves without a channel, and
/// resolves to None once the sender is gone.
async fn changed(rx: &mut Option<watch::Receiver<bool>>) -> Option<bool> {
    match rx {
        Some(rx) => match rx.changed().await {
            Ok(()) => Some(*rx.borrow_and_update()),
            Err(_) => None,
        },
        None => std::future::pending().await,
    }
}

/// Send a FramebufferUpdateRequest.
async fn send_update_request(
    writer: &mut OwnedWriteHalf,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    incremental: bool,
) -> Result<()> {
    let mut msg = [0u8; 10];
    msg[0] = 3;
    msg[1] = incremental as u8;
    msg[2..4].copy_from_slice(&x.to_be_bytes());
    msg[4..6].copy_from_slice(&y.to_be_bytes());
    msg[6..8].copy_from_slice(&width.to_be_bytes());
    msg[8..10].copy_from_slice(&height.to_be_bytes());
    writer.write_all(&msg).await?;
    writer.flush().await?;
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

/// Read Tight's compact length representation (1–3 bytes).
async fn read_compact_len(reader: &mut BufReader<OwnedReadHalf>) -> Result<usize> {
    let mut b = [0u8; 1];
    reader.read_exact(&mut b).await?;
    let mut len = (b[0] & 0x7f) as usize;
    if b[0] & 0x80 != 0 {
        reader.read_exact(&mut b).await?;
        len |= ((b[0] & 0x7f) as usize) << 7;
        if b[0] & 0x80 != 0 {
            reader.read_exact(&mut b).await?;
            len |= (b[0] as usize) << 14;
        }
    }
    Ok(len)
}

/// Handle one FramebufferUpdate message (type byte already consumed).
async fn handle_framebuffer_update(
    reader: &mut BufReader<OwnedReadHalf>,
    fb: &SharedFramebuffer,
    width: &mut u16,
    height: &mut u16,
    tight: &mut TightStreams,
    scratch: &mut Scratch,
    tiles: Option<&Arc<TileQueue>>,
) -> Result<()> {
    let mut header = [0u8; 3];
    reader.read_exact(&mut header).await?;
    let num_rects = u16::from_be_bytes([header[1], header[2]]);

    // Browser-side decode: forward compressed tiles, don't decode here.
    if let Some(q) = tiles {
        return passthrough_rects(reader, q, num_rects, width, height).await;
    }

    let mut dirty: Option<Rect> = None;

    for _ in 0..num_rects {
        let mut rect_header = [0u8; 12];
        reader.read_exact(&mut rect_header).await?;

        let rx = u16::from_be_bytes([rect_header[0], rect_header[1]]);
        let ry = u16::from_be_bytes([rect_header[2], rect_header[3]]);
        let rw = u16::from_be_bytes([rect_header[4], rect_header[5]]);
        let rh = u16::from_be_bytes([rect_header[6], rect_header[7]]);
        let encoding = i32::from_be_bytes([
            rect_header[8],
            rect_header[9],
            rect_header[10],
            rect_header[11],
        ]);

        match encoding {
            ENC_LAST_RECT => break,
            ENC_DESKTOP_SIZE => {
                *width = rw;
                *height = rh;
                let mut st = fb.state.lock().unwrap();
                st.width = rw;
                st.height = rh;
                st.pixels = vec![0u8; rw as usize * rh as usize * 4];
                st.dirty = Some(Rect { x: 0, y: 0, w: rw, h: rh });
                dirty = st.dirty;
                info!("Desktop resized to {}x{}", rw, rh);
                continue;
            }
            ENC_CURSOR => {
                // Rich cursor pseudo-encoding: pixels + bitmask. We don't
                // render a local cursor yet, so consume and discard.
                let px_len = rw as usize * rh as usize * 4;
                let mask_len = ((rw as usize + 7) / 8) * rh as usize;
                skip_exact(reader, px_len + mask_len).await?;
                continue;
            }
            ENC_RAW => {
                decode_raw(reader, fb, scratch, rx, ry, rw, rh).await?;
            }
            ENC_COPYRECT => {
                let mut src = [0u8; 4];
                reader.read_exact(&mut src).await?;
                let sx = u16::from_be_bytes([src[0], src[1]]);
                let sy = u16::from_be_bytes([src[2], src[3]]);
                copy_rect(fb, sx, sy, rx, ry, rw, rh);
            }
            ENC_TIGHT => {
                decode_tight(reader, fb, tight, scratch, rx, ry, rw, rh).await?;
            }
            other => {
                bail!("Unsupported encoding {} for {}x{} rect", other, rw, rh);
            }
        }

        if rw > 0 && rh > 0 {
            dirty = Some(Rect::union(dirty, Rect { x: rx, y: ry, w: rw, h: rh }));
        }
    }

    // Publish: bump frame number and accumulate the dirty region.
    {
        let mut st = fb.state.lock().unwrap();
        st.frame_number = st.frame_number.wrapping_add(1).max(1);
        if let Some(d) = dirty {
            st.dirty = Some(Rect::union(st.dirty, d));
        }
    }

    Ok(())
}

/// Forward this update's rectangles as COMPRESSED tiles (no pixel decode), for
/// the webview to decode. Handles only the encodings our server emits.
async fn passthrough_rects(
    reader: &mut BufReader<OwnedReadHalf>,
    queue: &Arc<TileQueue>,
    num_rects: u16,
    width: &mut u16,
    height: &mut u16,
) -> Result<()> {
    let mut batch: Vec<TileMsg> = Vec::new();

    for _ in 0..num_rects {
        let mut rh_buf = [0u8; 12];
        reader.read_exact(&mut rh_buf).await?;
        let rx = u16::from_be_bytes([rh_buf[0], rh_buf[1]]);
        let ry = u16::from_be_bytes([rh_buf[2], rh_buf[3]]);
        let rw = u16::from_be_bytes([rh_buf[4], rh_buf[5]]);
        let rh = u16::from_be_bytes([rh_buf[6], rh_buf[7]]);
        let encoding = i32::from_be_bytes([rh_buf[8], rh_buf[9], rh_buf[10], rh_buf[11]]);

        match encoding {
            ENC_LAST_RECT => break,
            ENC_DESKTOP_SIZE => {
                *width = rw;
                *height = rh;
                batch.push(TileMsg { kind: TILE_DESKTOP, x: 0, y: 0, w: rw, h: rh, data: Vec::new() });
            }
            ENC_CURSOR => {
                let px_len = rw as usize * rh as usize * 4;
                let mask_len = ((rw as usize + 7) / 8) * rh as usize;
                skip_exact(reader, px_len + mask_len).await?;
            }
            ENC_RAW => {
                let mut data = vec![0u8; rw as usize * rh as usize * 4];
                reader.read_exact(&mut data).await?;
                batch.push(TileMsg { kind: TILE_RAW_RGBA, x: rx, y: ry, w: rw, h: rh, data });
            }
            ENC_COPYRECT => {
                let mut src = [0u8; 4];
                reader.read_exact(&mut src).await?;
                batch.push(TileMsg { kind: TILE_COPYRECT, x: rx, y: ry, w: rw, h: rh, data: src.to_vec() });
            }
            ENC_TIGHT => {
                let tile = passthrough_tight(reader, rx, ry, rw, rh).await?;
                batch.push(tile);
            }
            other => bail!("passthrough: unsupported encoding {}", other),
        }
    }

    if !batch.is_empty() {
        let mut q = queue.lock().unwrap();
        q.extend(batch);
        // Bound memory if the webview stops draining.
        let len = q.len();
        if len > 20000 {
            q.drain(0..len - 20000);
        }
    }
    Ok(())
}

/// Parse one Tight rectangle's structure and return it as a compressed tile,
/// without decoding pixels. Mirrors the subset our server's encoder emits.
async fn passthrough_tight(
    reader: &mut BufReader<OwnedReadHalf>,
    rx: u16,
    ry: u16,
    rw: u16,
    rh: u16,
) -> Result<TileMsg> {
    let mut ctl = [0u8; 1];
    reader.read_exact(&mut ctl).await?;
    let comp = ctl[0] >> 4;

    if comp == 0x08 {
        // Fill: one 3-byte TPIXEL.
        let mut tpx = [0u8; 3];
        reader.read_exact(&mut tpx).await?;
        return Ok(TileMsg { kind: TILE_FILL, x: rx, y: ry, w: rw, h: rh, data: tpx.to_vec() });
    }
    if comp == 0x09 {
        // JPEG.
        let len = read_compact_len(reader).await?;
        let mut data = vec![0u8; len];
        reader.read_exact(&mut data).await?;
        return Ok(TileMsg { kind: TILE_JPEG, x: rx, y: ry, w: rw, h: rh, data });
    }
    if comp > 0x09 {
        bail!("passthrough tight: bad control {:#x}", ctl[0]);
    }

    // Basic compression. Our server only uses the copy filter (no explicit
    // filter byte). Reject anything else — those servers use the Rust decoder.
    if comp & 0x04 != 0 {
        bail!("passthrough tight: explicit filter not supported");
    }
    let row_size = rw as usize * 3; // copy filter → 3-byte TPIXELs
    let data_len = row_size * rh as usize;
    if data_len < TIGHT_MIN_TO_COMPRESS {
        let mut data = vec![0u8; data_len];
        reader.read_exact(&mut data).await?;
        Ok(TileMsg { kind: TILE_RGB24, x: rx, y: ry, w: rw, h: rh, data })
    } else {
        let len = read_compact_len(reader).await?;
        let mut data = vec![0u8; len];
        reader.read_exact(&mut data).await?;
        Ok(TileMsg { kind: TILE_ZLIB_RGB, x: rx, y: ry, w: rw, h: rh, data })
    }
}

/// Raw encoding: RGBX → RGBA blit.
async fn decode_raw(
    reader: &mut BufReader<OwnedReadHalf>,
    fb: &SharedFramebuffer,
    scratch: &mut Scratch,
    rx: u16,
    ry: u16,
    rw: u16,
    rh: u16,
) -> Result<()> {
    let total = rw as usize * rh as usize * 4;
    scratch.net.resize(total, 0);
    reader.read_exact(&mut scratch.net).await?;

    // RGBX → RGBA in place (just force alpha).
    for px in scratch.net.chunks_exact_mut(4) {
        px[3] = 255;
    }

    blit(fb, &scratch.net, rx, ry, rw, rh);
    Ok(())
}

/// Copy a decoded RGBA region into the shared framebuffer.
fn blit(fb: &SharedFramebuffer, rgba: &[u8], rx: u16, ry: u16, rw: u16, rh: u16) {
    let mut st = fb.state.lock().unwrap();
    let stride = st.width as usize * 4;
    let row_bytes = rw as usize * 4;
    for row in 0..rh as usize {
        let src = row * row_bytes;
        let dst = (ry as usize + row) * stride + rx as usize * 4;
        if dst + row_bytes <= st.pixels.len() && src + row_bytes <= rgba.len() {
            st.pixels[dst..dst + row_bytes].copy_from_slice(&rgba[src..src + row_bytes]);
        }
    }
}

/// CopyRect: move a region within the framebuffer (overlap-safe).
fn copy_rect(fb: &SharedFramebuffer, sx: u16, sy: u16, dx: u16, dy: u16, w: u16, h: u16) {
    let mut st = fb.state.lock().unwrap();
    let stride = st.width as usize * 4;
    let row_bytes = w as usize * 4;
    let copy_row = |pixels: &mut Vec<u8>, row: usize| {
        let src = (sy as usize + row) * stride + sx as usize * 4;
        let dst = (dy as usize + row) * stride + dx as usize * 4;
        if src + row_bytes <= pixels.len() && dst + row_bytes <= pixels.len() {
            pixels.copy_within(src..src + row_bytes, dst);
        }
    };
    if dy <= sy {
        for row in 0..h as usize {
            copy_row(&mut st.pixels, row);
        }
    } else {
        for row in (0..h as usize).rev() {
            copy_row(&mut st.pixels, row);
        }
    }
}

/// Fill a rect with a solid RGBA color.
fn fill_rect(fb: &SharedFramebuffer, color: [u8; 4], rx: u16, ry: u16, rw: u16, rh: u16) {
    let mut st = fb.state.lock().unwrap();
    let stride = st.width as usize * 4;
    for row in 0..rh as usize {
        let start = (ry as usize + row) * stride + rx as usize * 4;
        let end = start + rw as usize * 4;
        if end <= st.pixels.len() {
            for px in st.pixels[start..end].chunks_exact_mut(4) {
                px.copy_from_slice(&color);
            }
        }
    }
}

const TIGHT_MIN_TO_COMPRESS: usize = 12;

/// Tight encoding decoder: fill, JPEG, and basic (copy / palette / gradient
/// filters). The CollabVNC server sends JPEG for rich rectangles.
async fn decode_tight(
    reader: &mut BufReader<OwnedReadHalf>,
    fb: &SharedFramebuffer,
    tight: &mut TightStreams,
    scratch: &mut Scratch,
    rx: u16,
    ry: u16,
    rw: u16,
    rh: u16,
) -> Result<()> {
    let mut ctl = [0u8; 1];
    reader.read_exact(&mut ctl).await?;

    // Low 4 bits: reset the corresponding persistent zlib streams.
    for stream_id in 0..4 {
        if ctl[0] & (1 << stream_id) != 0 {
            tight.reset(stream_id);
        }
    }
    let comp = ctl[0] >> 4;

    // Solid fill: one TPIXEL (3 bytes since we forced depth-24 / max-255).
    if comp == 0x08 {
        let mut tpx = [0u8; 3];
        reader.read_exact(&mut tpx).await?;
        fill_rect(fb, [tpx[0], tpx[1], tpx[2], 255], rx, ry, rw, rh);
        return Ok(());
    }

    // JPEG: read the JFIF stream, decode to RGB, blit as RGBA.
    if comp == 0x09 {
        let len = read_compact_len(reader).await?;
        scratch.net.resize(len, 0);
        reader.read_exact(&mut scratch.net).await?;

        let pixels = {
            let mut dec = jpeg_decoder::Decoder::new(&scratch.net[..]);
            dec.decode()
                .map_err(|e| anyhow::anyhow!("tight jpeg decode: {}", e))?
        };

        let count = rw as usize * rh as usize;
        scratch.rgba.resize(count * 4, 0);
        if pixels.len() >= count * 3 {
            // RGB (3 bytes/pixel)
            for (i, px) in pixels.chunks_exact(3).take(count).enumerate() {
                let o = i * 4;
                scratch.rgba[o] = px[0];
                scratch.rgba[o + 1] = px[1];
                scratch.rgba[o + 2] = px[2];
                scratch.rgba[o + 3] = 255;
            }
        } else if pixels.len() >= count {
            // Grayscale (1 byte/pixel) — replicate across channels.
            for (i, &g) in pixels.iter().take(count).enumerate() {
                let o = i * 4;
                scratch.rgba[o] = g;
                scratch.rgba[o + 1] = g;
                scratch.rgba[o + 2] = g;
                scratch.rgba[o + 3] = 255;
            }
        } else {
            bail!(
                "tight jpeg: decoded {} bytes for {}x{} rect",
                pixels.len(),
                rw,
                rh
            );
        }
        blit(fb, &scratch.rgba, rx, ry, rw, rh);
        return Ok(());
    }

    if comp > 0x09 {
        bail!("Tight: invalid compression control {:#x}", ctl[0]);
    }

    // Basic compression. Bits 0-1 select the zlib stream, bit 2 means an
    // explicit filter id follows.
    let stream_id = (comp & 0x03) as usize;
    let filter_id = if comp & 0x04 != 0 {
        let mut f = [0u8; 1];
        reader.read_exact(&mut f).await?;
        f[0]
    } else {
        0 // copy filter
    };

    // Palette filter reads its palette before the pixel data.
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let row_size: usize;
    match filter_id {
        0 | 2 => {
            // Copy / gradient: 3-byte TPIXELs.
            row_size = rw as usize * 3;
        }
        1 => {
            let mut n = [0u8; 1];
            reader.read_exact(&mut n).await?;
            let num_colors = n[0] as usize + 1;
            let mut pal_raw = vec![0u8; num_colors * 3];
            reader.read_exact(&mut pal_raw).await?;
            palette = pal_raw
                .chunks_exact(3)
                .map(|c| [c[0], c[1], c[2], 255])
                .collect();
            row_size = if num_colors <= 2 {
                (rw as usize + 7) / 8
            } else {
                rw as usize
            };
        }
        other => bail!("Tight: unknown filter {}", other),
    }

    let data_len = row_size * rh as usize;
    scratch.decoded.resize(data_len, 0);

    if data_len < TIGHT_MIN_TO_COMPRESS {
        reader.read_exact(&mut scratch.decoded).await?;
    } else {
        let compressed_len = read_compact_len(reader).await?;
        scratch.net.resize(compressed_len, 0);
        reader.read_exact(&mut scratch.net).await?;
        let (net, decoded) = (&scratch.net, &mut scratch.decoded);
        tight.inflate(stream_id, net, decoded)?;
    }

    // Apply the filter → RGBA.
    let out_len = rw as usize * rh as usize * 4;
    scratch.rgba.resize(out_len, 0);

    match filter_id {
        0 => {
            // Copy: TPIXEL → RGBA
            for (src, dst) in scratch
                .decoded
                .chunks_exact(3)
                .zip(scratch.rgba.chunks_exact_mut(4))
            {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = 255;
            }
        }
        1 => {
            let w = rw as usize;
            if palette.len() <= 2 {
                // 1 bit per pixel, MSB first, rows padded to byte boundary.
                for row in 0..rh as usize {
                    for col in 0..w {
                        let byte = scratch.decoded[row * row_size + col / 8];
                        let bit = (byte >> (7 - (col % 8))) & 1;
                        let color = palette.get(bit as usize).copied().unwrap_or([0, 0, 0, 255]);
                        let off = (row * w + col) * 4;
                        scratch.rgba[off..off + 4].copy_from_slice(&color);
                    }
                }
            } else {
                for (i, &idx) in scratch.decoded.iter().enumerate() {
                    let color = palette
                        .get(idx as usize)
                        .copied()
                        .unwrap_or([0, 0, 0, 255]);
                    let off = i * 4;
                    if off + 4 <= scratch.rgba.len() {
                        scratch.rgba[off..off + 4].copy_from_slice(&color);
                    }
                }
            }
        }
        2 => {
            // Gradient filter: P = clamp(L + U - UL) per channel.
            let w = rw as usize;
            let mut prev_row = vec![0u8; w * 3];
            let mut cur_row = vec![0u8; w * 3];
            for row in 0..rh as usize {
                for col in 0..w {
                    for ch in 0..3 {
                        let left = if col > 0 { cur_row[(col - 1) * 3 + ch] as i32 } else { 0 };
                        let upper = prev_row[col * 3 + ch] as i32;
                        let upper_left = if col > 0 { prev_row[(col - 1) * 3 + ch] as i32 } else { 0 };
                        let prediction = (left + upper - upper_left).clamp(0, 255);
                        let raw = scratch.decoded[row * row_size + col * 3 + ch] as i32;
                        cur_row[col * 3 + ch] = ((raw + prediction) & 0xff) as u8;
                    }
                    let off = (row * w + col) * 4;
                    scratch.rgba[off] = cur_row[col * 3];
                    scratch.rgba[off + 1] = cur_row[col * 3 + 1];
                    scratch.rgba[off + 2] = cur_row[col * 3 + 2];
                    scratch.rgba[off + 3] = 255;
                }
                std::mem::swap(&mut prev_row, &mut cur_row);
            }
        }
        _ => unreachable!(),
    }

    blit(fb, &scratch.rgba, rx, ry, rw, rh);
    Ok(())
}

/// VNC DES challenge response (security type 2). VNC uses DES with the
/// password as key, each key byte bit-reversed.
fn vnc_des_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let mut pw = [0u8; 8];
    for (i, b) in password.bytes().take(8).enumerate() {
        pw[i] = b;
    }
    vnc_des_with_key(&pw, challenge)
}

/// The same, from the password's first 8 bytes (zero-padded). The server side
/// uses this to check a standard viewer's answer.
pub(crate) fn vnc_des_with_key(pw: &[u8; 8], challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (i, b) in pw.iter().enumerate() {
        key[i] = b.reverse_bits();
    }
    let mut response = [0u8; 16];
    for block in 0..2 {
        let mut data = [0u8; 8];
        data.copy_from_slice(&challenge[block * 8..block * 8 + 8]);
        des_encrypt_block(&key, &mut data);
        response[block * 8..block * 8 + 8].copy_from_slice(&data);
    }
    response
}

// ---- Minimal DES (encrypt only) for VNC auth ----
// Standard DES tables; operates on one 8-byte block.

#[rustfmt::skip]
const DES_IP: [u8; 64] = [
    58,50,42,34,26,18,10,2, 60,52,44,36,28,20,12,4,
    62,54,46,38,30,22,14,6, 64,56,48,40,32,24,16,8,
    57,49,41,33,25,17, 9,1, 59,51,43,35,27,19,11,3,
    61,53,45,37,29,21,13,5, 63,55,47,39,31,23,15,7,
];
#[rustfmt::skip]
const DES_FP: [u8; 64] = [
    40,8,48,16,56,24,64,32, 39,7,47,15,55,23,63,31,
    38,6,46,14,54,22,62,30, 37,5,45,13,53,21,61,29,
    36,4,44,12,52,20,60,28, 35,3,43,11,51,19,59,27,
    34,2,42,10,50,18,58,26, 33,1,41, 9,49,17,57,25,
];
#[rustfmt::skip]
const DES_PC1: [u8; 56] = [
    57,49,41,33,25,17, 9, 1,58,50,42,34,26,18,
    10, 2,59,51,43,35,27,19,11, 3,60,52,44,36,
    63,55,47,39,31,23,15, 7,62,54,46,38,30,22,
    14, 6,61,53,45,37,29,21,13, 5,28,20,12, 4,
];
#[rustfmt::skip]
const DES_PC2: [u8; 48] = [
    14,17,11,24, 1, 5, 3,28,15, 6,21,10,
    23,19,12, 4,26, 8,16, 7,27,20,13, 2,
    41,52,31,37,47,55,30,40,51,45,33,48,
    44,49,39,56,34,53,46,42,50,36,29,32,
];
const DES_SHIFTS: [u8; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
#[rustfmt::skip]
const DES_E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9,
     8, 9,10,11,12,13,12,13,14,15,16,17,
    16,17,18,19,20,21,20,21,22,23,24,25,
    24,25,26,27,28,29,28,29,30,31,32, 1,
];
#[rustfmt::skip]
const DES_P: [u8; 32] = [
    16, 7,20,21,29,12,28,17, 1,15,23,26, 5,18,31,10,
     2, 8,24,14,32,27, 3, 9,19,13,30, 6,22,11, 4,25,
];
#[rustfmt::skip]
const DES_SBOX: [[u8; 64]; 8] = [
    [14, 4,13, 1, 2,15,11, 8, 3,10, 6,12, 5, 9, 0, 7,
      0,15, 7, 4,14, 2,13, 1,10, 6,12,11, 9, 5, 3, 8,
      4, 1,14, 8,13, 6, 2,11,15,12, 9, 7, 3,10, 5, 0,
     15,12, 8, 2, 4, 9, 1, 7, 5,11, 3,14,10, 0, 6,13],
    [15, 1, 8,14, 6,11, 3, 4, 9, 7, 2,13,12, 0, 5,10,
      3,13, 4, 7,15, 2, 8,14,12, 0, 1,10, 6, 9,11, 5,
      0,14, 7,11,10, 4,13, 1, 5, 8,12, 6, 9, 3, 2,15,
     13, 8,10, 1, 3,15, 4, 2,11, 6, 7,12, 0, 5,14, 9],
    [10, 0, 9,14, 6, 3,15, 5, 1,13,12, 7,11, 4, 2, 8,
     13, 7, 0, 9, 3, 4, 6,10, 2, 8, 5,14,12,11,15, 1,
     13, 6, 4, 9, 8,15, 3, 0,11, 1, 2,12, 5,10,14, 7,
      1,10,13, 0, 6, 9, 8, 7, 4,15,14, 3,11, 5, 2,12],
    [ 7,13,14, 3, 0, 6, 9,10, 1, 2, 8, 5,11,12, 4,15,
     13, 8,11, 5, 6,15, 0, 3, 4, 7, 2,12, 1,10,14, 9,
     10, 6, 9, 0,12,11, 7,13,15, 1, 3,14, 5, 2, 8, 4,
      3,15, 0, 6,10, 1,13, 8, 9, 4, 5,11,12, 7, 2,14],
    [ 2,12, 4, 1, 7,10,11, 6, 8, 5, 3,15,13, 0,14, 9,
     14,11, 2,12, 4, 7,13, 1, 5, 0,15,10, 3, 9, 8, 6,
      4, 2, 1,11,10,13, 7, 8,15, 9,12, 5, 6, 3, 0,14,
     11, 8,12, 7, 1,14, 2,13, 6,15, 0, 9,10, 4, 5, 3],
    [12, 1,10,15, 9, 2, 6, 8, 0,13, 3, 4,14, 7, 5,11,
     10,15, 4, 2, 7,12, 9, 5, 6, 1,13,14, 0,11, 3, 8,
      9,14,15, 5, 2, 8,12, 3, 7, 0, 4,10, 1,13,11, 6,
      4, 3, 2,12, 9, 5,15,10,11,14, 1, 7, 6, 0, 8,13],
    [ 4,11, 2,14,15, 0, 8,13, 3,12, 9, 7, 5,10, 6, 1,
     13, 0,11, 7, 4, 9, 1,10,14, 3, 5,12, 2,15, 8, 6,
      1, 4,11,13,12, 3, 7,14,10,15, 6, 8, 0, 5, 9, 2,
      6,11,13, 8, 1, 4,10, 7, 9, 5, 0,15,14, 2, 3,12],
    [13, 2, 8, 4, 6,15,11, 1,10, 9, 3,14, 5, 0,12, 7,
      1,15,13, 8,10, 3, 7, 4,12, 5, 6,11, 0,14, 9, 2,
      7,11, 4, 1, 9,12,14, 2, 0, 6,10,13,15, 3, 5, 8,
      2, 1,14, 7, 4,10, 8,13,15,12, 9, 0, 3, 5, 6,11],
];

fn des_encrypt_block(key: &[u8; 8], block: &mut [u8; 8]) {
    // Key schedule
    let key_bits: Vec<u8> = (0..64)
        .map(|i| (key[i / 8] >> (7 - i % 8)) & 1)
        .collect();
    let mut cd: Vec<u8> = DES_PC1.iter().map(|&p| key_bits[p as usize - 1]).collect();
    let mut subkeys = [[0u8; 48]; 16];
    for (round, &shift) in DES_SHIFTS.iter().enumerate() {
        for _ in 0..shift {
            let c0 = cd[0];
            let d0 = cd[28];
            for i in 0..27 {
                cd[i] = cd[i + 1];
                cd[28 + i] = cd[29 + i];
            }
            cd[27] = c0;
            cd[55] = d0;
        }
        for (i, &p) in DES_PC2.iter().enumerate() {
            subkeys[round][i] = cd[p as usize - 1];
        }
    }

    // Initial permutation
    let bits: Vec<u8> = (0..64)
        .map(|i| (block[i / 8] >> (7 - i % 8)) & 1)
        .collect();
    let mut lr: Vec<u8> = DES_IP.iter().map(|&p| bits[p as usize - 1]).collect();

    for round in 0..16 {
        let (l, r) = lr.split_at(32);
        let mut expanded = [0u8; 48];
        for (i, &p) in DES_E.iter().enumerate() {
            expanded[i] = r[p as usize - 1] ^ subkeys[round][i];
        }
        let mut sbox_out = [0u8; 32];
        for s in 0..8 {
            let b = &expanded[s * 6..s * 6 + 6];
            let row = ((b[0] << 1) | b[5]) as usize;
            let col = ((b[1] << 3) | (b[2] << 2) | (b[3] << 1) | b[4]) as usize;
            let val = DES_SBOX[s][row * 16 + col];
            for bit in 0..4 {
                sbox_out[s * 4 + bit] = (val >> (3 - bit)) & 1;
            }
        }
        let mut f_out = [0u8; 32];
        for (i, &p) in DES_P.iter().enumerate() {
            f_out[i] = sbox_out[p as usize - 1];
        }
        let new_r: Vec<u8> = (0..32).map(|i| l[i] ^ f_out[i]).collect();
        let new_l: Vec<u8> = r.to_vec();
        lr = [new_l, new_r].concat();
    }

    // Swap halves + final permutation
    let (l, r) = lr.split_at(32);
    let pre_output: Vec<u8> = [r.to_vec(), l.to_vec()].concat();
    let out_bits: Vec<u8> = DES_FP.iter().map(|&p| pre_output[p as usize - 1]).collect();
    for byte in block.iter_mut() {
        *byte = 0;
    }
    for (i, &bit) in out_bits.iter().enumerate() {
        block[i / 8] |= bit << (7 - i % 8);
    }
}
