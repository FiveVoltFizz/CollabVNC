//! Browser web client. Serves the web UI over HTTP and streams pixels + input
//! over WebSocket, so anyone can connect with just a browser — no install.
//!
//! Two ports: an HTTP port (default 8080) serving the page, and a WebSocket
//! port (default 8081) carrying binary tile batches (server→browser) and text
//! JSON input messages (browser→server). The page is told the WS port via a
//! `__WS_PORT__` placeholder so it can dial back to the same host.
//!
//! The page's colour themes come from `GET /themes.json`; the host's default
//! theme is also written into the page's head, so it paints in it at once.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use collabvnc_vnc::{encode_web_update, snapshot_update, InputClient, InputSink, ServeOpts, Surface};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use collabvnc_clip::Engine as Clipboard;
use crate::security::Security;
use crate::MonitorPos;
use collabvnc_core::auth;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

const INDEX_HTML: &str = include_str!("../web/index.html");
const PAIR_HTML: &str = include_str!("../web/pair.html");

/// What a phone needs to add this server: shown as a QR code at `/pair`
/// (the tray's "Connect a phone").
pub struct Pairing {
    pub vnc_port: u16,
    pub collab_port: u16,
}
const WEB_JS: &str = include_str!("../web/web.js");
// The module registry (Settings → Modules), shared with the desktop app.
const MODULES_JS: &str = include_str!("../../dist/modules.js");
// The app icon (tab / bookmark / home-screen) and the logo mark the page draws
// as a mask in its theme colour.
const FAVICON_ICO: &[u8] = include_bytes!("../web/favicon.ico");
const ICON_PNG: &[u8] = include_bytes!("../web/icon.png");
const LOGO_PNG: &[u8] = include_bytes!("../web/logo.png");
// The terminal panel: xterm.js (MIT, see web/vendor/LICENSE-xterm.txt).
const XTERM_JS: &str = include_str!("../web/vendor/xterm.js");
const XTERM_CSS: &str = include_str!("../web/vendor/xterm.css");
const XTERM_FIT_JS: &str = include_str!("../web/vendor/addon-fit.js");

/// The themes the page offers: the built-in ones plus `<data-dir>/themes`,
/// loaded once at startup.
pub struct WebThemes {
    /// A `<style>` setting the host's default theme, for the page's head.
    style: String,
    /// `{"default": "<id>", "themes": [...]}` for `GET /themes.json`.
    json: String,
}

impl WebThemes {
    pub fn load(dir: &Path, default: &str) -> Arc<Self> {
        let loaded = collabvnc_core::theme::load(Some(dir));
        for e in &loaded.errors {
            warn!("theme skipped: {} (in {})", e, dir.display());
        }
        let theme = match loaded.themes.iter().find(|t| t.id == default) {
            Some(t) => t,
            None => {
                let ids: Vec<&str> = loaded.themes.iter().map(|t| t.id.as_str()).collect();
                warn!("no theme {:?}; using {} (themes: {})", default, loaded.themes[0].id, ids.join(", "));
                &loaded.themes[0]
            }
        };
        info!("Web client theme: {} ({} available)", theme.name, loaded.themes.len());
        Arc::new(Self {
            style: format!("<style id=\"hostTheme\">:root {{ {} }}</style>", theme.css_vars()),
            json: serde_json::json!({ "default": theme.id, "themes": loaded.themes }).to_string(),
        })
    }
}

/// Start the HTTP page server and the WebSocket pixel/input server.
#[allow(clippy::too_many_arguments)]
pub async fn start_web(
    surface: Arc<Mutex<Surface>>,
    frame_rx: watch::Receiver<u64>,
    input: Arc<dyn InputSink>,
    clip: Arc<Clipboard>,
    clip_rx: watch::Receiver<String>,
    http_addr: &str,
    ws_addr: &str,
    ws_port: u16,
    opts: ServeOpts,
    // Loopback address of the collab hub, e.g. "127.0.0.1:5901". Browser
    // `/collab` WebSockets are bridged to it so web clients get chat/notes/
    // strokes/file-transfer through the same Hub as desktop clients.
    collab_connect: String,
    // Shared, switchable capture-monitor index, and the number of displays.
    monitor: Arc<AtomicUsize>,
    monitor_count: usize,
    // Where the framebuffer sits on the virtual desktop (for the desktop map).
    mon_pos: Arc<MonitorPos>,
    themes: Arc<WebThemes>,
    // The login: asked once, when the browser connects.
    security: Arc<Security>,
    // The MCP endpoint for AI agents at /mcp, when it's on.
    mcp: Option<Arc<crate::mcp::Mcp>>,
    pairing: Arc<Pairing>,
) -> Result<()> {
    let http_security = security.clone();
    let http = TcpListener::bind(http_addr)
        .await
        .with_context(|| format!("cannot bind web HTTP listener on {}", http_addr))?;
    tokio::spawn(async move {
        loop {
            match http.accept().await {
                Ok((stream, peer)) => {
                    tokio::spawn(serve_http(
                        stream,
                        peer,
                        ws_port,
                        themes.clone(),
                        mcp.clone(),
                        pairing.clone(),
                        http_security.clone(),
                    ));
                }
                Err(e) => {
                    warn!("web http accept error: {}", e);
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
        }
    });

    let ws = TcpListener::bind(ws_addr)
        .await
        .with_context(|| format!("cannot bind web WS listener on {}", ws_addr))?;
    tokio::spawn(async move {
        loop {
            match ws.accept().await {
                Ok((stream, peer)) => {
                    let surface = surface.clone();
                    let frame_rx = frame_rx.clone();
                    let input = input.clone();
                    let clip = clip.clone();
                    let clip_rx = clip_rx.clone();
                    let collab_connect = collab_connect.clone();
                    let monitor = monitor.clone();
                    let mon_pos = mon_pos.clone();
                    let security = security.clone();
                    tokio::spawn(async move {
                        info!("web viewer connected: {}", peer);
                        if let Err(e) = handle_ws(
                            stream, surface, frame_rx, input, clip, clip_rx, opts, collab_connect,
                            monitor, monitor_count, mon_pos, security,
                        )
                        .await
                        {
                            info!("web viewer {} ended: {}", peer, e);
                        }
                    });
                }
                Err(e) => {
                    warn!("web ws accept error: {}", e);
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
        }
    });

    Ok(())
}

async fn serve_http(
    mut stream: TcpStream,
    peer: std::net::SocketAddr,
    ws_port: u16,
    themes: Arc<WebThemes>,
    mcp: Option<Arc<crate::mcp::Mcp>>,
    pairing: Arc<Pairing>,
    security: Arc<Security>,
) {
    let mut buf = [0u8; 2048];
    let n = match stream.read(&mut buf).await {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");

    // AI agents: the MCP endpoint reads whole requests itself.
    if path == "/mcp" || path.starts_with("/mcp?") {
        match mcp {
            Some(m) if m.enabled() => m.serve(stream, buf[..n].to_vec()).await,
            _ => {
                let body = "MCP is off on this server (turn on AI agents (MCP) in a client's Settings → Modules, \
                            or start the server with --mcp)";
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        }
        return;
    }

    let (content_type, body): (&str, Vec<u8>) = match path {
        // Only for the person at this computer: the tray opens it here.
        "/pair" if peer.ip().is_loopback() => (
            "text/html; charset=utf-8",
            pair_page(&pairing, &security, &themes.style).into_bytes(),
        ),
        "/" | "/index.html" => (
            "text/html; charset=utf-8",
            INDEX_HTML
                .replace("__WS_PORT__", &ws_port.to_string())
                .replace("<!--__HOST_THEME__-->", &themes.style)
                .into_bytes(),
        ),
        "/web.js" => ("application/javascript", WEB_JS.as_bytes().to_vec()),
        "/modules.js" => ("application/javascript", MODULES_JS.as_bytes().to_vec()),
        "/themes.json" => ("application/json", themes.json.clone().into_bytes()),
        "/favicon.ico" => ("image/x-icon", FAVICON_ICO.to_vec()),
        "/icon.png" => ("image/png", ICON_PNG.to_vec()),
        "/logo.png" => ("image/png", LOGO_PNG.to_vec()),
        "/vendor/xterm.js" => ("application/javascript", XTERM_JS.as_bytes().to_vec()),
        "/vendor/xterm.css" => ("text/css", XTERM_CSS.as_bytes().to_vec()),
        "/vendor/addon-fit.js" => ("application/javascript", XTERM_FIT_JS.as_bytes().to_vec()),
        _ => {
            let _ = stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return;
        }
    };

    // The page and its script are embedded in this binary and change with every
    // server build, so they must never be served from a browser's cache: with no
    // cache headers at all, heuristic caching keeps an upgraded server showing
    // the previous UI until the user manually hard-reloads.
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store, must-revalidate\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        content_type,
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(&body).await;
}

#[derive(Deserialize)]
struct InputMsg {
    t: String,
    buttons: Option<u8>,
    x: Option<u16>,
    y: Option<u16>,
    down: Option<bool>,
    keysym: Option<u32>,
    text: Option<String>,
    i: Option<usize>,
}

fn handle_input_msg(
    text: &str,
    input: &InputClient,
    clip: &Arc<Clipboard>,
    monitor: &Arc<AtomicUsize>,
) {
    if let Ok(m) = serde_json::from_str::<InputMsg>(text) {
        match m.t.as_str() {
            "ptr" => {
                if let (Some(b), Some(x), Some(y)) = (m.buttons, m.x, m.y) {
                    input.pointer(b, x, y);
                }
            }
            "key" => {
                if let (Some(d), Some(k)) = (m.down, m.keysym) {
                    input.key(d, k);
                }
            }
            "clip" => {
                if let Some(txt) = m.text {
                    clip.set_text(txt, "a browser viewer");
                }
            }
            "mon" => {
                if let Some(i) = m.i {
                    monitor.store(i, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_ws(
    stream: TcpStream,
    surface: Arc<Mutex<Surface>>,
    mut frame_rx: watch::Receiver<u64>,
    input: Arc<dyn InputSink>,
    clip: Arc<Clipboard>,
    mut clip_rx: watch::Receiver<String>,
    opts: ServeOpts,
    collab_connect: String,
    monitor: Arc<AtomicUsize>,
    monitor_count: usize,
    mon_pos: Arc<MonitorPos>,
    security: Arc<Security>,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    collabvnc_vnc::keep_alive(&stream);
    let peer = stream.peer_addr()?;

    // Capture the requested path during the handshake so we can route the
    // pixel/input socket ("/") apart from the collaboration socket ("/collab").
    let path = Arc::new(Mutex::new(String::new()));
    let path_cb = path.clone();
    let ws = tokio_tungstenite::accept_hdr_async(stream, move |req: &Request, resp: Response| {
        *path_cb.lock().unwrap() = req.uri().path().to_string();
        Ok::<Response, ErrorResponse>(resp)
    })
    .await?;
    let path = path.lock().unwrap().clone();

    if path.starts_with("/collab") {
        return collab_bridge(ws, &collab_connect, peer).await;
    }

    let (mut tx, mut rx) = ws.split();
    if !web_login(&mut tx, &mut rx, &security, peer).await? {
        return Ok(());
    }
    // Counted as watching only once in: a refused login never starts capture.
    let _viewer = collabvnc_vnc::SurfaceViewer::new(&surface);

    // Hello: the server's version, dimensions so the client can size its
    // canvas, and the host's desktop geometry so it can draw the desktop map.
    let (w, h, init_size_gen) = {
        let s = surface.lock().unwrap();
        let (w, h) = s.dims();
        (w, h, s.size_gen())
    };
    tx.send(Message::Text(format!(
        "{{\"t\":\"hello\",\"v\":\"{}\",\"w\":{},\"h\":{},{}}}",
        collabvnc_core::version::label(),
        w,
        h,
        monitors_fields(&monitor, monitor_count, &mon_pos)
    )))
    .await?;

    // Input + incoming clipboard reader.
    // Dropped with the reader task, which releases any button still held.
    let input_reader = InputClient::new(input.clone());
    let clip_reader = clip.clone();
    let monitor_reader = monitor.clone();
    let reader = tokio::spawn(async move {
        while let Some(msg) = rx.next().await {
            match msg {
                Ok(Message::Text(t)) => handle_input_msg(&t, &input_reader, &clip_reader, &monitor_reader),
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
    });

    // Pixel push loop (server-driven, lowest latency). Also forwards host
    // clipboard changes as text messages.
    let mut acked = 0u64;
    let mut last_size_gen = init_size_gen;
    let mut first = true;
    let mut last_clip = clip_rx.borrow().clone();
    // Desktop geometry last sent, so a monitor switch (which moves and usually
    // resizes the captured region) pushes a fresh map without polling. Rebuilding
    // the payload enumerates the host's displays, so only do it when the capture
    // target actually moved — or once every couple of seconds, which is what
    // catches a display being rearranged under an unchanged capture target.
    let mut last_mons = monitors_fields(&monitor, monitor_count, &mon_pos);
    let mut last_key = mons_key(&monitor, &mon_pos);
    let mut last_check = std::time::Instant::now();
    loop {
        loop {
            let (seq, sg) = {
                let s = surface.lock().unwrap();
                (s.seq(), s.size_gen())
            };
            if first || sg != last_size_gen || seq != acked {
                break;
            }
            tokio::select! {
                r = frame_rx.changed() => {
                    if r.is_err() { reader.abort(); return Ok(()); }
                }
                r = clip_rx.changed() => {
                    if r.is_ok() && send_web_clip(&mut tx, &clip_rx, &mut last_clip).await.is_err() {
                        reader.abort();
                        return Ok(());
                    }
                }
            }
        }

        // Forward any host clipboard change before the frame.
        if send_web_clip(&mut tx, &clip_rx, &mut last_clip).await.is_err() {
            break;
        }

        // Push the desktop map whenever the captured region moved or resized.
        let key = mons_key(&monitor, &mon_pos);
        let stale = last_check.elapsed() >= std::time::Duration::from_secs(2);
        if key != last_key || stale {
            last_key = key;
            last_check = std::time::Instant::now();
            let mons = monitors_fields(&monitor, monitor_count, &mon_pos);
            if mons != last_mons {
                last_mons = mons;
                let msg = format!("{{\"t\":\"mons\",{}}}", last_mons);
                if tx.send(Message::Text(msg)).await.is_err() {
                    break;
                }
            }
        }

        // Snapshot under the lock; encode (JPEG/zlib) AFTER releasing it so the
        // capture thread is never starved.
        let (snap, new_seq, new_size_gen) = {
            let s = surface.lock().unwrap();
            let from = if first { 0 } else { acked };
            (snapshot_update(&s, from, last_size_gen), s.seq(), s.size_gen())
        };
        acked = new_seq;
        last_size_gen = new_size_gen;
        first = false;

        let batch = encode_web_update(&snap, opts);
        if tx.send(Message::Binary(batch)).await.is_err() {
            break;
        }
    }

    reader.abort();
    Ok(())
}

/// The browser's login, when the server has a password: a challenge, which
/// the page answers with a proof made from the password the person types
/// (see `collabvnc_core::auth`). Then a ticket for the video stream. Once per
/// connection; the frames after it aren't touched. Ok(true): let in.
async fn web_login<S, R>(tx: &mut S, rx: &mut R, security: &Security, peer: std::net::SocketAddr) -> Result<bool>
where
    S: futures_util::Sink<Message> + Unpin,
    R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let gate = &security.gate;
    let Some(login) = &gate.login else { return Ok(true) };
    let fail = |reason: &str| Message::Text(serde_json::json!({ "t": "auth_fail", "reason": reason }).to_string());
    if gate.locked_out(peer.ip()) {
        let _ = tx.send(fail("too many wrong passwords; try again in a minute")).await;
        return Ok(false);
    }
    let challenge = auth::random_bytes(16);
    let ask = serde_json::json!({
        "t": "auth",
        "salt": login.salt,
        "iter": login.iterations,
        "challenge": auth::hex(&challenge),
    });
    if tx.send(Message::Text(ask.to_string())).await.is_err() {
        return Ok(false);
    }
    // Two minutes: the page asks its person for the password first.
    let answer = match tokio::time::timeout(std::time::Duration::from_secs(120), rx.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<serde_json::Value>(&t)
            .ok()
            .and_then(|v| v.get("proof").and_then(|p| p.as_str()).and_then(auth::unhex)),
        _ => None,
    };
    let Some(answer) = answer else { return Ok(false) };
    if !gate.check(&challenge, &answer) {
        gate.record_failure(peer.ip());
        warn!("web login from {} failed: wrong password", peer);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let _ = tx.send(fail("wrong password")).await;
        return Ok(false);
    }
    let ok = serde_json::json!({ "t": "auth_ok", "ticket": security.ticket });
    Ok(tx.send(Message::Text(ok.to_string())).await.is_ok())
}

/// Cheap change detector for the desktop map: the capture target plus the
/// rectangle it covers, all from atomics. Enumerating displays is the expensive
/// part, so it only happens once this changes.
fn mons_key(monitor: &Arc<AtomicUsize>, mon_pos: &Arc<MonitorPos>) -> (usize, i32, i32, u32, u32) {
    let r = mon_pos.rect().unwrap_or_default();
    (monitor.load(Ordering::Relaxed), r.x, r.y, r.w, r.h)
}

/// The desktop-geometry fields shared by the `hello` and `mons` messages:
/// display count, current selection, every display's rectangle on the virtual
/// desktop, the rectangle the framebuffer currently covers, and the host's OS
/// (for OS-specific controls such as switching macOS desktops). Emitted as a
/// JSON object body (no braces) so both messages can embed it.
fn monitors_fields(
    monitor: &Arc<AtomicUsize>,
    monitor_count: usize,
    mon_pos: &Arc<MonitorPos>,
) -> String {
    let layout: Vec<String> = crate::desktop_layout()
        .into_iter()
        .map(|r| format!("[{},{},{},{}]", r.x, r.y, r.w, r.h))
        .collect();
    let cap = match mon_pos.rect() {
        Some(r) => format!("[{},{},{},{}]", r.x, r.y, r.w, r.h),
        None => "null".to_string(),
    };
    format!(
        "\"mons\":{},\"mon\":{},\"layout\":[{}],\"cap\":{},\"os\":\"{}\"",
        monitor_count,
        monitor.load(Ordering::Relaxed),
        layout.join(","),
        cap,
        std::env::consts::OS
    )
}

/// Bridge a browser `/collab` WebSocket to the collab Hub over loopback TCP.
/// Each WS text frame is one collab JSON message → forwarded as a newline-
/// terminated line to the Hub; each line the Hub sends back → one WS text frame.
/// The Hub performs all chat/notes/strokes/file-transfer logic unchanged.
async fn collab_bridge(
    ws: tokio_tungstenite::WebSocketStream<TcpStream>,
    collab_connect: &str,
    peer: std::net::SocketAddr,
) -> Result<()> {
    let tcp = TcpStream::connect(collab_connect)
        .await
        .with_context(|| format!("collab bridge: cannot reach hub at {}", collab_connect))?;
    tcp.set_nodelay(true).ok();
    let (tcp_read, mut tcp_write) = tcp.into_split();
    // Which browser this is, so the hub counts its wrong passwords against it.
    let via = format!("{}\n", serde_json::json!({ "type": "via", "peer": peer.to_string() }));
    tcp_write.write_all(via.as_bytes()).await?;
    let mut hub_lines = BufReader::new(tcp_read).lines();
    let (mut ws_tx, mut ws_rx) = ws.split();

    // Hub → browser.
    let to_ws = tokio::spawn(async move {
        while let Ok(Some(line)) = hub_lines.next_line().await {
            if ws_tx.send(Message::Text(line)).await.is_err() {
                break;
            }
        }
        let _ = ws_tx.send(Message::Close(None)).await;
    });

    // Browser → Hub.
    while let Some(msg) = ws_rx.next().await {
        match msg {
            Ok(Message::Text(mut t)) => {
                if !t.ends_with('\n') {
                    t.push('\n');
                }
                if tcp_write.write_all(t.as_bytes()).await.is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }

    to_ws.abort();
    Ok(())
}

/// Send the host clipboard to the web client as a text message if it changed.
async fn send_web_clip<S>(
    tx: &mut S,
    clip_rx: &watch::Receiver<String>,
    last: &mut String,
) -> Result<()>
where
    S: futures_util::Sink<Message> + Unpin,
{
    let cur = clip_rx.borrow().clone();
    if cur != *last {
        *last = cur.clone();
        if !cur.is_empty() {
            let msg = serde_json::json!({ "t": "clip", "text": cur }).to_string();
            tx.send(Message::Text(msg))
                .await
                .map_err(|_| anyhow::anyhow!("ws clip send failed"))?;
        }
    }
    Ok(())
}

/// The `/pair` page: a QR code holding a `collabvnc://pair` link with this
/// computer's address, ports, name and TLS identity, which the phone app
/// reads to add the server and trust it without asking.
fn pair_page(p: &Pairing, security: &Security, theme_style: &str) -> String {
    let address = lan_address().unwrap_or_else(|| "this-computer".into());
    let name = sysinfo::System::host_name().unwrap_or_else(|| "CollabVNC server".into());
    let fp_hex = security.fingerprint.as_deref().unwrap_or("").replace(':', "");
    let mut link = format!(
        "collabvnc://pair?h={}&p={}&c={}&n={}",
        address,
        p.vnc_port,
        p.collab_port,
        pct(&name)
    );
    if !fp_hex.is_empty() {
        link.push_str("&fp=");
        link.push_str(&fp_hex);
    }
    if security.required() {
        link.push_str("&pw=1");
    }
    let qr = qrcode::QrCode::with_error_correction_level(link.as_bytes(), qrcode::EcLevel::M)
        .map(|c| {
            c.render::<qrcode::render::svg::Color>()
                .quiet_zone(false)
                .dark_color(qrcode::render::svg::Color("#000"))
                .light_color(qrcode::render::svg::Color("#fff"))
                .build()
        })
        .unwrap_or_default();
    let note = if security.required() {
        "The phone asks for this server's password once, when it connects."
    } else {
        "<span class=\"warn\">This server has no password:</span> anyone on the network can connect. \
         Set one with collabvnc-server --set-password."
    };
    PAIR_HTML
        .replace("<!--__HOST_THEME__-->", theme_style)
        .replace("__QR_SVG__", &qr)
        .replace("__NAME__", &html_escape(&name))
        .replace("__ADDRESS__", &format!("{}:{}", address, p.vnc_port))
        .replace(
            "__FINGERPRINT__",
            &security.fingerprint.clone().unwrap_or_else(|| "none (not encrypted)".into()),
        )
        .replace("__NOTE__", note)
}

/// This computer's address on the local network: the one its traffic leaves
/// from (no packet is sent).
fn lan_address() -> Option<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}

/// Percent-encodes a URL query value.
fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{:02X}", b),
        })
        .collect()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}
