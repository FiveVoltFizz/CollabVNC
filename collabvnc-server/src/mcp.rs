//! The server's built-in MCP endpoint, for AI agents: `http://<host>:8080/mcp`
//! (the browser client's port), MCP's Streamable HTTP transport.
//!
//! An agent connects straight to the server, with no CollabVNC client in
//! between: it runs commands, reads and writes files, chats with the people
//! watching, and sees and controls the screen. Everything runs here, in the
//! server, so a screenshot is a read of the frame the server already has and
//! a click goes straight to the input injector.
//!
//! Off unless the server is started with `--mcp` (or switched on in Settings).
//! It asks for what the rest of the server asks for: nothing on a server
//! without a password, and the server's password (`Authorization: Bearer
//! <password>`) on one with. Commands need a password, as they do for
//! viewers. The endpoint is plain HTTP, like the browser client: use it on a
//! trusted network or a VPN. It never touches the pixel or video streams.
//!
//! `--mcp-trace <file>` appends one JSON line per tool call (the tool, its
//! arguments, how long it took, what came back and how big it was), to see
//! where agents spend their time and what trips them up.
//!
//! Costs nothing while no agent calls it: no threads or timers run (the only
//! timer, which stops keeping the frame fresh, exists while an agent is
//! looking at the screen), and nothing here sits on the capture or stream
//! paths. Tools run on blocking threads, the heavy ones below normal priority.

use collabvnc_clip::Engine as Clipboard;
use crate::host;
use crate::security::Security;
use crate::{desktop, Hub, MonitorPos};
use anyhow::{anyhow, Context, Result};
use base64::Engine;
use collabvnc_core::auth;
use collabvnc_core::collab_wire::{CollabChatMsg, ServerMsg};
use collabvnc_vnc::agent::{self, text};
use collabvnc_vnc::{InputClient, InputSink, Surface, SurfaceViewer};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{info, warn};

/// The token file earlier versions kept (MCP now uses the server's password).
pub const OLD_TOKEN_FILE: &str = "mcp-token.txt";
/// How long after the last screen tool the frame is still kept current for
/// the agent. While it is, the capture copies every frame to the CPU, which
/// a server serving only video otherwise skips; after it, the next screen
/// tool waits for one fresh copy (a frame or two).
const KEEP_FRESH: Duration = Duration::from_secs(10);

tokio::task_local! {
    /// Who's calling: the MCP session (`Mcp-Session-Id`, given out at
    /// `initialize`), or the connection for a client that doesn't keep one.
    /// Names the agent in the chat, the audit log and "who's using it" when
    /// several are connected.
    static CALLER: String;
}
/// Largest request accepted (a write_file of a big text file).
const MAX_BODY: usize = 64 * 1024 * 1024;

/// Whether the endpoint answers: switched live from a client's Settings
/// (`ClientMsg::SetMcp`, logged-in viewers only) and remembered in
/// `<data-dir>/mcp-enabled.txt`. Without that file, `--mcp` decides.
pub struct McpSwitch {
    /// The endpoint exists (the server has its web port); false otherwise.
    pub available: AtomicBool,
    on: AtomicBool,
    file: std::path::PathBuf,
}

const SWITCH_FILE: &str = "mcp-enabled.txt";

impl McpSwitch {
    pub fn load(data_dir: &Path, flag: bool) -> Self {
        let file = data_dir.join(SWITCH_FILE);
        let on = match std::fs::read_to_string(&file) {
            Ok(s) => s.trim() == "on",
            Err(_) => flag,
        };
        Self { available: AtomicBool::new(false), on: AtomicBool::new(on), file }
    }
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }
    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Relaxed)
    }
    /// Whether the switch was remembered from Settings, not taken from `--mcp`.
    pub fn remembered(&self) -> bool {
        self.file.exists()
    }
    /// Turn it on or off and remember that. False if nothing changed.
    pub fn set(&self, on: bool) -> bool {
        if self.on.swap(on, Ordering::Relaxed) == on {
            return false;
        }
        if let Err(e) = std::fs::write(&self.file, if on { "on\n" } else { "off\n" }) {
            warn!("cannot remember the MCP switch in {}: {}", self.file.display(), e);
        }
        true
    }
}


/// The screen and input, when this server captures its own screen.
pub struct ScreenParts {
    pub surface: Arc<Mutex<Surface>>,
    pub input: Arc<dyn InputSink>,
    pub view_only: bool,
    pub clipboard: Arc<Clipboard>,
    /// Where the framebuffer sits on the desktop, to place windows and
    /// controls on the screenshot.
    pub mon_pos: Arc<MonitorPos>,
}

/// A picture made for a screenshot or zoom, given again while nothing in its
/// part of the screen changes.
struct CachedShot {
    rect: (u32, u32, u32, u32),
    size_gen: u64,
    /// The frame's `seq` when it was read.
    seq: u64,
    shot: agent::Shot,
}

/// What the latest screenshot showed: its top-left corner in framebuffer
/// pixels, framebuffer pixels per screenshot pixel, and which display.
#[derive(Clone, Copy)]
struct View {
    ox: f64,
    oy: f64,
    scale: f64,
    display: Option<usize>,
}

pub struct Mcp {
    /// Itself, for the timer that runs while the frame is kept fresh.
    me: Weak<Mcp>,
    hub: Arc<Hub>,
    security: Arc<Security>,
    /// Passwords that passed, as keyed hashes (the real check is slow on
    /// purpose, and agents send the password with every request).
    accepted: Mutex<Vec<[u8; 32]>>,
    /// This run's key for those hashes.
    cache_key: Vec<u8>,
    screen: Option<ScreenParts>,
    /// The agent's own input connection, so what it holds is its own and is
    /// let go of if it goes.
    input: Mutex<Option<InputClient>>,
    /// Keeps the frame up to date for screenshots (capture skips copying it
    /// while nobody reads it), until the agent stops looking (KEEP_FRESH).
    viewer: Mutex<Option<(SurfaceViewer, Instant)>>,
    /// What the latest screenshot showed, which the coordinates an agent
    /// gives are in. None before the first.
    view: Mutex<Option<View>>,
    /// The agent's pointer as last shown to the people watching: buttons, x, y.
    last_pointer: Mutex<Option<(u8, u16, u16)>>,
    /// Who's calling (from `initialize`), by session or connection, for the
    /// chat and the audit log.
    clients: Mutex<HashMap<String, String>>,
    /// The latest to connect, for a caller not seen at `initialize`.
    last_client: Mutex<Option<String>>,
    /// `--mcp-trace`: one JSON line per tool call.
    trace: Mutex<Option<std::fs::File>>,
    /// The latest few pictures made, newest last.
    shots: Mutex<Vec<CachedShot>>,
}

impl Mcp {
    /// Commands for agents: allowed on this server, and only with a password
    /// (as for viewers: without one, anyone who can reach it could run them).
    fn commands(&self) -> bool {
        self.security.viewer_commands()
    }

    fn commands_off(&self) -> anyhow::Error {
        if self.security.commands {
            anyhow!(
                "commands need a password on this server, for agents as for people: its owner can set \
                 one with collabvnc-server --set-password (or the installer's password option)"
            )
        } else {
            anyhow!(
                "commands are off on this server: its owner can start it with --allow-commands \
                 (the installer's \"Allow commands\" option)"
            )
        }
    }

    /// No password on the server: everyone in. With one: the request must
    /// carry it (`Authorization: Bearer <password>`), with the same limit on
    /// wrong guesses as the other ports.
    async fn authorize(&self, req: &Request, peer: &str) -> std::result::Result<(), (u16, &'static str, Vec<u8>, Vec<(String, String)>)> {
        if !self.security.required() {
            return Ok(());
        }
        let refuse = |status: u16, msg: &str| {
            (status, "text/plain", msg.as_bytes().to_vec(), vec![("WWW-Authenticate".to_string(), "Bearer".to_string())])
        };
        let header = req.headers.get("authorization").map(String::as_str).unwrap_or("");
        let password = match header.split_once(' ') {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim(),
            _ => "",
        };
        if password.is_empty() {
            warn!("MCP request from {} refused: no password", peer);
            return Err(refuse(401, "this server has a password: send it as Authorization: Bearer <password>"));
        }
        let seen = auth::derive_key(password, &self.cache_key, 1);
        let known = self.accepted.lock().unwrap().iter().any(|h| h.iter().zip(seen.iter()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0);
        if known {
            return Ok(());
        }
        let ip = peer.parse::<std::net::SocketAddr>().map(|a| a.ip()).unwrap_or(std::net::IpAddr::from([0, 0, 0, 0]));
        if self.security.gate.locked_out(ip) {
            warn!("MCP request from {} refused: too many wrong passwords", peer);
            return Err(refuse(429, "too many wrong passwords from here; wait a minute"));
        }
        let gate = self.security.gate.clone();
        let pw = password.to_string();
        let ok = tokio::task::spawn_blocking(move || gate.check_password(&pw)).await.unwrap_or(false);
        if !ok {
            self.security.gate.record_failure(ip);
            warn!("MCP request from {} refused: wrong password", peer);
            return Err(refuse(401, "wrong password"));
        }
        let mut a = self.accepted.lock().unwrap();
        if a.len() >= 8 {
            a.remove(0);
        }
        a.push(seen);
        Ok(())
    }

    /// Whether the endpoint answers right now (see [`McpSwitch`]).
    pub fn enabled(&self) -> bool {
        self.hub.mcp.is_on()
    }

    pub fn new(hub: Arc<Hub>, security: Arc<Security>, screen: Option<ScreenParts>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            hub,
            security,
            accepted: Mutex::new(Vec::new()),
            cache_key: auth::random_bytes(32),
            screen,
            input: Mutex::new(None),
            viewer: Mutex::new(None),
            view: Mutex::new(None),
            last_pointer: Mutex::new(None),
            clients: Mutex::new(HashMap::new()),
            last_client: Mutex::new(None),
            trace: Mutex::new(None),
            shots: Mutex::new(Vec::new()),
        })
    }

    /// Append a line per tool call to `path` (`--mcp-trace`).
    pub fn set_trace(&self, path: &Path) -> Result<()> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("cannot open the MCP trace {}", path.display()))?;
        *self.trace.lock().unwrap() = Some(f);
        Ok(())
    }

    fn trace_line(&self, line: Value) {
        use std::io::Write;
        if let Some(f) = self.trace.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{}", line);
        }
    }

    fn tracing(&self) -> bool {
        self.trace.lock().unwrap().is_some()
    }

    /// The calling agent's name.
    fn agent_name(&self) -> String {
        let caller = CALLER.try_with(|c| c.clone()).ok();
        if let Some(name) = caller.and_then(|c| self.clients.lock().unwrap().get(&c).cloned()) {
            return name;
        }
        self.last_client.lock().unwrap().clone().unwrap_or_else(|| "AI agent".into())
    }

    /// One HTTP connection: requests until it closes. `buf` holds what
    /// `web::serve_http` already read.
    pub async fn serve(self: Arc<Self>, mut stream: TcpStream, mut buf: Vec<u8>) {
        let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| "?".into());
        loop {
            let req = match read_request(&mut stream, &mut buf).await {
                Ok(Some(r)) => r,
                Ok(None) => return,
                Err(e) => {
                    let _ = respond(&mut stream, 400, "text/plain", e.to_string().as_bytes(), &[]).await;
                    return;
                }
            };
            let (status, ctype, body, extra) = self.handle(&req, &peer).await;
            if respond(&mut stream, status, ctype, &body, &extra).await.is_err() || req.close {
                return;
            }
        }
    }

    async fn handle(&self, req: &Request, peer: &str) -> (u16, &'static str, Vec<u8>, Vec<(String, String)>) {
        // A web page must never reach this (DNS rebinding): agents don't
        // send an Origin, browsers always do.
        if req.headers.contains_key("origin") {
            return (403, "text/plain", b"browsers may not use this endpoint".to_vec(), vec![]);
        }
        if let Err(refused) = self.authorize(req, peer).await {
            return refused;
        }
        if req.method != "POST" {
            // No server-initiated stream: everything is a reply to a POST.
            return (405, "text/plain", b"POST only".to_vec(), vec![("Allow".into(), "POST".into())]);
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&req.body) else {
            let e = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "not JSON" } });
            return (400, "application/json", e.to_string().into_bytes(), vec![]);
        };
        // The caller: its session, a new one when it starts, or else this
        // connection.
        let is_init = |m: &Value| m.get("method").and_then(|x| x.as_str()) == Some("initialize");
        let starts = match &msg {
            Value::Array(b) => b.iter().any(is_init),
            m => is_init(m),
        };
        let mut session = None;
        let caller = match req.headers.get("mcp-session-id") {
            Some(s) if !s.is_empty() => s.clone(),
            _ if starts => {
                let sid = auth::hex(&auth::random_bytes(16));
                session = Some(sid.clone());
                sid
            }
            _ => peer.to_string(),
        };
        let (status, ctype, body, mut extra) = CALLER.scope(caller, self.reply(msg, peer)).await;
        if let Some(sid) = session {
            extra.push(("Mcp-Session-Id".into(), sid));
        }
        (status, ctype, body, extra)
    }

    async fn reply(&self, msg: Value, peer: &str) -> (u16, &'static str, Vec<u8>, Vec<(String, String)>) {
        let replies: Vec<Value> = match msg {
            Value::Array(batch) => {
                let mut out = Vec::new();
                for m in batch {
                    if let Some(r) = self.rpc(m, peer).await {
                        out.push(r);
                    }
                }
                if out.is_empty() {
                    return (202, "text/plain", vec![], vec![]);
                }
                return (200, "application/json", Value::Array(out).to_string().into_bytes(), vec![]);
            }
            m => self.rpc(m, peer).await.into_iter().collect(),
        };
        match replies.into_iter().next() {
            Some(r) => (200, "application/json", r.to_string().into_bytes(), vec![]),
            None => (202, "text/plain", vec![], vec![]), // a notification
        }
    }

    /// One JSON-RPC message. None for notifications.
    async fn rpc(&self, msg: Value, peer: &str) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let who = params
                    .pointer("/clientInfo/name")
                    .and_then(|n| n.as_str())
                    .map(|n| format!("{} (AI)", n))
                    .unwrap_or_else(|| "AI agent".into());
                info!("MCP: {} connected from {}", who, peer);
                let caller = CALLER.try_with(|c| c.clone()).unwrap_or_else(|_| peer.to_string());
                if self.tracing() {
                    self.trace_line(json!({ "ts": now_ms(), "event": "initialize", "agent": who, "peer": peer }));
                }
                {
                    let mut clients = self.clients.lock().unwrap();
                    if clients.len() > 1000 {
                        clients.clear(); // a client that reconnects all day
                    }
                    clients.insert(caller, who.clone());
                }
                *self.last_client.lock().unwrap() = Some(who);
                let version = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18");
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "collabvnc", "version": collabvnc_core::version::label() },
                    "instructions": format!("{}{}", agent::INSTRUCTIONS, agent::SERVER_INSTRUCTIONS),
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                Ok(match self.call(name, &args, peer).await {
                    Ok(content) => json!({ "content": content, "isError": false }),
                    Err(e) => json!({ "content": [text(format!("{:#}", e))], "isError": true }),
                })
            }
            _ => Err(json!({ "code": -32601, "message": format!("no method {}", method) })),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        })
    }

    fn screen(&self) -> Result<&ScreenParts> {
        self.screen.as_ref().ok_or_else(|| anyhow!("this server proxies another VNC server, so it has no screen of its own"))
    }

    fn with_input<T>(&self, f: impl FnOnce(&InputClient) -> T) -> Result<T> {
        let sc = self.screen()?;
        if sc.view_only {
            return Err(anyhow!("this server is view-only (--view-only): no mouse or keyboard"));
        }
        let mut i = self.input.lock().unwrap();
        let client = i.get_or_insert_with(|| InputClient::new(sc.input.clone()));
        Ok(f(client))
    }

    /// Keep the frame up to date for the screen tools (capture skips copying
    /// it while nobody reads it), and if it wasn't, wait for it to catch up.
    async fn fresh(&self) -> Result<&ScreenParts> {
        let sc = self.screen()?;
        let fresh_start = {
            let mut v = self.viewer.lock().unwrap();
            match v.as_mut() {
                Some((_, at)) => {
                    *at = Instant::now();
                    false
                }
                None => {
                    self.shots.lock().unwrap().clear();
                    let others = sc.surface.lock().unwrap().viewers() > 0;
                    *v = Some((SurfaceViewer::new(&sc.surface), Instant::now()));
                    // Let go of the frame soon after the last screen tool; the
                    // timer ends with it, so an idle server runs none.
                    let weak = self.me.clone();
                    tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            let Some(m) = weak.upgrade() else { break };
                            let mut v = m.viewer.lock().unwrap();
                            match v.as_ref() {
                                Some((_, at)) if at.elapsed() > KEEP_FRESH => {
                                    *v = None;
                                    break;
                                }
                                Some(_) => {}
                                None => break,
                            }
                        }
                    });
                    !others
                }
            }
        };
        if fresh_start {
            // The capture writes the frame in on its next pass, changed or
            // not: wait for that (a frame or two; at most 1.5 s).
            let reads = sc.surface.lock().unwrap().reads();
            for _ in 0..150 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                if sc.surface.lock().unwrap().reads() != reads {
                    break;
                }
            }
        }
        Ok(sc)
    }

    /// Keep the frame current a while longer (a long wait_for_screen).
    fn still_looking(&self) {
        if let Some((_, at)) = self.viewer.lock().unwrap().as_mut() {
            *at = Instant::now();
        }
    }

    /// Each display's rectangle in framebuffer pixels (x, y, w, h), left to
    /// right. Empty when the platform doesn't report them.
    fn displays(&self) -> Vec<(u32, u32, u32, u32)> {
        let Ok(sc) = self.screen() else { return vec![] };
        let (fw, fh) = sc.surface.lock().unwrap().dims();
        let (ox, oy, k) = (
            sc.mon_pos.x.load(Ordering::Relaxed) as f64,
            sc.mon_pos.y.load(Ordering::Relaxed) as f64,
            sc.mon_pos.scale(),
        );
        let mut out: Vec<(u32, u32, u32, u32)> = crate::desktop_layout()
            .into_iter()
            .filter_map(|r| {
                let x0 = ((r.x as f64 - ox) * k).round().max(0.0);
                let y0 = ((r.y as f64 - oy) * k).round().max(0.0);
                let x1 = ((r.x as f64 - ox + r.w as f64) * k).round().min(fw as f64);
                let y1 = ((r.y as f64 - oy + r.h as f64) * k).round().min(fh as f64);
                (x1 > x0 && y1 > y0).then(|| (x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
            })
            .collect();
        out.sort_by_key(|d| (d.0, d.1));
        out
    }

    /// The view the agent's coordinates are in: the latest screenshot's, or
    /// before any, what a whole-screen screenshot would be.
    fn view(&self) -> Result<View> {
        if let Some(v) = *self.view.lock().unwrap() {
            return Ok(v);
        }
        let (w, h) = self.screen()?.surface.lock().unwrap().dims();
        let scale = (w as f64 / agent::MAX_W as f64).max(h as f64 / agent::MAX_H as f64).max(1.0);
        Ok(View { ox: 0.0, oy: 0.0, scale, display: None })
    }

    async fn screenshot(&self, display: Option<usize>) -> Result<Vec<Value>> {
        let sc = self.fresh().await?;
        let displays = self.displays();
        let rect = match display {
            None => None,
            Some(n) if displays.len() > 1 => Some(*displays.get(n.wrapping_sub(1)).ok_or_else(|| {
                anyhow!("there's no display {} (this computer has {})", n, displays.len())
            })?),
            Some(1) => None,
            Some(n) => return Err(anyhow!("there's no display {} (this computer has one)", n)),
        };
        let (w, h) = {
            let (w, h) = sc.surface.lock().unwrap().dims();
            (w as u32, h as u32)
        };
        let r = rect.unwrap_or((0, 0, w, h));
        let shot = self.picture(sc, r).await?;
        *self.view.lock().unwrap() = Some(View {
            ox: r.0 as f64,
            oy: r.1 as f64,
            scale: shot.scale,
            display: rect.and(display),
        });
        let mut t = match (rect, display) {
            (Some(_), Some(n)) => format!(
                "Screenshot {}x{} of display {} ({}x{}). Coordinates are pixels of this image.",
                shot.width, shot.height, n, r.2, r.3
            ),
            _ => format!(
                "Screenshot {}x{} (the screen is {}x{}). Coordinates are pixels of this image.",
                shot.width, shot.height, w, h
            ),
        };
        if displays.len() > 1 && rect.is_none() {
            let list: Vec<String> =
                displays.iter().enumerate().map(|(i, d)| format!("{} = {}x{}", i + 1, d.2, d.3)).collect();
            t.push_str(&format!(
                " It shows {} displays, left to right ({}); screenshot with display shows one in more detail.",
                displays.len(),
                list.join(", ")
            ));
        }
        if let Some(why) = crate::input::blocker() {
            t.push_str(&format!(" Note: mouse and keyboard input isn't reaching this computer right now: {}.", why));
        }
        let others = self.others_in_use();
        if !others.is_empty() {
            t.push_str(&format!(
                " In use by: {}. Check with them (ask_user) before using the mouse or keyboard.",
                crate::usage::describe(&others)
            ));
        }
        Ok(vec![image(&shot.jpeg), text(t)])
    }

    /// A picture of `rect` (framebuffer pixels), scaled to fit. Made without
    /// copying the frame or holding its lock for more than a short copy (see
    /// [`render`]), so it doesn't hold up the stream; and while nothing in
    /// `rect` has changed since the last picture of it, that one again,
    /// without reading a pixel.
    async fn picture(&self, sc: &ScreenParts, rect: (u32, u32, u32, u32)) -> Result<agent::Shot> {
        let (size_gen, hit) = {
            let s = sc.surface.lock().unwrap();
            let g = s.size_gen();
            let shots = self.shots.lock().unwrap();
            let hit = shots
                .iter()
                .find(|c| c.rect == rect && c.size_gen == g && s.changes_since(c.seq, Some(rect)).0 == 0)
                .map(|c| c.shot.clone());
            (g, hit)
        };
        if let Some(shot) = hit {
            return Ok(shot);
        }
        let surface = sc.surface.clone();
        let (shot, seq) = tokio::task::spawn_blocking(move || render(&surface, rect, size_gen)).await??;
        let mut shots = self.shots.lock().unwrap();
        shots.retain(|c| c.rect != rect);
        if shots.len() >= 4 {
            shots.remove(0);
        }
        shots.push(CachedShot { rect, size_gen, seq, shot: shot.clone() });
        Ok(shot)
    }

    /// Screenshot coordinates → framebuffer pixels.
    fn map(&self, x: f64, y: f64) -> Result<(u16, u16)> {
        let sc = self.screen()?;
        let v = self.view()?;
        let (w, h) = sc.surface.lock().unwrap().dims();
        let cx = (v.ox + x * v.scale).round().clamp(0.0, w.saturating_sub(1) as f64);
        let cy = (v.oy + y * v.scale).round().clamp(0.0, h.saturating_sub(1) as f64);
        Ok((cx as u16, cy as u16))
    }

    /// A screenshot-pixel rectangle → framebuffer pixels, inside the frame.
    fn map_rect(&self, x: f64, y: f64, w: f64, h: f64) -> Result<(u32, u32, u32, u32)> {
        let v = self.view()?;
        let (fw, fh) = self.screen()?.surface.lock().unwrap().dims();
        let x0 = (v.ox + x * v.scale).round().clamp(0.0, fw as f64);
        let y0 = (v.oy + y * v.scale).round().clamp(0.0, fh as f64);
        let x1 = (v.ox + (x + w) * v.scale).round().clamp(0.0, fw as f64);
        let y1 = (v.oy + (y + h) * v.scale).round().clamp(0.0, fh as f64);
        if x1 <= x0 || y1 <= y0 {
            return Err(anyhow!("that rectangle is outside the screen"));
        }
        Ok((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// Which display (1, 2, ...) a desktop rectangle's middle is on, when
    /// there's more than one.
    fn display_of(&self, r: (i32, i32, i32, i32)) -> Option<usize> {
        let displays = self.displays();
        if displays.len() < 2 {
            return None;
        }
        let sc = self.screen().ok()?;
        let k = sc.mon_pos.scale();
        let cx = ((r.0 as f64 + r.2 as f64 / 2.0) - sc.mon_pos.x.load(Ordering::Relaxed) as f64) * k;
        let cy = ((r.1 as f64 + r.3 as f64 / 2.0) - sc.mon_pos.y.load(Ordering::Relaxed) as f64) * k;
        displays
            .iter()
            .position(|d| cx >= d.0 as f64 && cy >= d.1 as f64 && cx < (d.0 + d.2) as f64 && cy < (d.1 + d.3) as f64)
            .map(|i| i + 1)
    }

    /// A desktop rectangle (windows, controls) → screenshot pixels.
    fn desk_to_shot(&self, r: (i32, i32, i32, i32)) -> Result<(i64, i64, i64, i64)> {
        let sc = self.screen()?;
        let v = self.view()?;
        let k = sc.mon_pos.scale();
        let ox = sc.mon_pos.x.load(Ordering::Relaxed) as f64;
        let oy = sc.mon_pos.y.load(Ordering::Relaxed) as f64;
        let f = |d: f64, o: f64, vo: f64| ((((d - o) * k) - vo) / v.scale).round() as i64;
        let (x0, y0) = (f(r.0 as f64, ox, v.ox), f(r.1 as f64, oy, v.oy));
        let (x1, y1) = (f((r.0 + r.2) as f64, ox, v.ox), f((r.1 + r.3) as f64, oy, v.oy));
        Ok((x0, y0, x1 - x0, y1 - y0))
    }

    /// Screenshot pixels → desktop pixels (windows, controls).
    fn shot_to_desk(&self, x: f64, y: f64) -> Result<(i32, i32)> {
        let sc = self.screen()?;
        let v = self.view()?;
        let k = sc.mon_pos.scale();
        let ox = sc.mon_pos.x.load(Ordering::Relaxed) as f64;
        let oy = sc.mon_pos.y.load(Ordering::Relaxed) as f64;
        Ok((((v.ox + x * v.scale) / k + ox).round() as i32, ((v.oy + y * v.scale) / k + oy).round() as i32))
    }

    /// A screenshot length → desktop pixels.
    fn shot_len_to_desk(&self, n: f64) -> Result<i32> {
        let sc = self.screen()?;
        Ok((n * self.view()?.scale / sc.mon_pos.scale()).round() as i32)
    }

    /// A desktop point → framebuffer pixels, for the mouse.
    fn desk_to_fb(&self, x: i32, y: i32) -> Result<(u16, u16)> {
        let sc = self.screen()?;
        let (w, h) = sc.surface.lock().unwrap().dims();
        let k = sc.mon_pos.scale();
        let fx = ((x as f64 - sc.mon_pos.x.load(Ordering::Relaxed) as f64) * k).round();
        let fy = ((y as f64 - sc.mon_pos.y.load(Ordering::Relaxed) as f64) * k).round();
        if fx < 0.0 || fy < 0.0 || fx >= w as f64 || fy >= h as f64 {
            return Err(anyhow!("that control isn't on the shared screen"));
        }
        Ok((fx as u16, fy as u16))
    }

    async fn zoom(&self, x: f64, y: f64, w: f64, h: f64) -> Result<Vec<Value>> {
        let sc = self.fresh().await?;
        let v = self.view()?;
        let r = self.map_rect(x, y, w, h)?;
        let shot = self.picture(sc, r).await?;
        // Screenshot pixels per zoomed pixel.
        let k = shot.scale / v.scale;
        Ok(vec![
            image(&shot.jpeg),
            text(format!(
                "Zoomed in on ({}, {}) {}x{} of the screenshot: {}x{}, {:.1}x the screenshot's detail{}. \
                 Clicks still use screenshot coordinates: a point (a, b) here is ({} + a*{:.3}, {} + b*{:.3}) there.",
                x,
                y,
                w,
                h,
                shot.width,
                shot.height,
                1.0 / k,
                if shot.scale <= 1.0 { ", the screen's own pixels" } else { "" },
                x,
                k,
                y,
                k
            )),
        ])
    }

    /// Wait until the screen (or a part of it) stops changing, or changes.
    async fn wait_for_screen(&self, a: &Value) -> Result<String> {
        let sc = self.fresh().await?;
        let num = |k: &str| a.get(k).and_then(|v| v.as_f64());
        let region = match (num("x"), num("y"), num("width"), num("height")) {
            (Some(x), Some(y), Some(w), Some(h)) => Some(self.map_rect(x, y, w, h)?),
            (None, None, None, None) => None,
            _ => return Err(anyhow!("a region needs all of x, y, width and height")),
        };
        let until_change = match a.get("until").and_then(|v| v.as_str()).unwrap_or("still") {
            "still" => false,
            "change" => true,
            other => return Err(anyhow!("until is \"still\" or \"change\", not {:?}", other)),
        };
        let quiet = Duration::from_millis(a.get("quiet_ms").and_then(|v| v.as_u64()).unwrap_or(700).clamp(100, 30_000));
        let timeout = Duration::from_secs_f64(num("timeout_seconds").unwrap_or(15.0).clamp(0.5, 120.0));
        // A blinking text cursor changes a tile or two; in a small region
        // every change counts.
        let tiles = region.map_or(usize::MAX, |r| ((r.2 as usize + 63) / 64) * ((r.3 as usize + 63) / 64));
        let least = if tiles <= 16 { 1 } else { 3 };
        let start = Instant::now();
        let mut seen = sc.surface.lock().unwrap().seq();
        let mut last_change = start;
        let mut changes = 0u32;
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.still_looking();
            let (n, seq) = {
                let s = sc.surface.lock().unwrap();
                (s.changes_since(seen, region).0, s.seq())
            };
            seen = seq;
            if n >= least {
                last_change = Instant::now();
                changes += 1;
                if until_change {
                    return Ok(format!("the screen changed after {:.1} s", start.elapsed().as_secs_f64()));
                }
            }
            if !until_change && last_change.elapsed() >= quiet {
                return Ok(if changes == 0 {
                    format!("the screen was already still (nothing changed for {:.1} s)", quiet.as_secs_f64())
                } else {
                    format!("the screen settled after {:.1} s", last_change.duration_since(start).as_secs_f64())
                });
            }
            if start.elapsed() >= timeout {
                return Ok(if until_change {
                    format!("nothing changed in {:.0} s", timeout.as_secs_f64())
                } else {
                    format!("the screen was still changing after {:.0} s (an animation or a video?)", timeout.as_secs_f64())
                });
            }
        }
    }

    /// Refuse input that Windows would silently drop, saying why. Otherwise
    /// the agent is about to use the computer: others see it as in use.
    fn check_input(&self) -> Result<()> {
        if let Some(why) = crate::input::blocker() {
            return Err(anyhow!("not done: mouse and keyboard input isn't reaching this computer: {}", why));
        }
        self.hub.usage.agent(&self.agent_name());
        self.hub.in_use_changed();
        Ok(())
    }

    /// Show the people watching where the agent's pointer is: each move, and
    /// a press or release of a button. Only as the agent acts; a pointer
    /// that hasn't moved and kept its buttons isn't sent again.
    fn show_pointer(&self, buttons: u8, x: u16, y: u16) {
        let action = {
            let mut last = self.last_pointer.lock().unwrap();
            let prev = last.replace((buttons, x, y));
            let held = |b: u8| b & 0x07;
            match prev {
                Some(p) if p == (buttons, x, y) => return,
                _ if buttons & 0x78 != 0 => "scroll",
                Some((pb, _, _)) if held(buttons) & !held(pb) != 0 => "press",
                None if held(buttons) != 0 => "press",
                Some((pb, _, _)) if held(pb) & !held(buttons) != 0 => "release",
                _ => "move",
            }
        };
        self.hub.broadcast(&ServerMsg::AgentPointer { agent: self.agent_name(), x, y, action: action.into(), rect: None });
    }

    /// Show the people watching the control an agent works by name (a
    /// desktop rectangle), when it's on the shared screen.
    fn show_element(&self, r: (i32, i32, i32, i32)) {
        let (Ok((x0, y0)), Ok((x1, y1))) =
            (self.desk_to_fb(r.0, r.1), self.desk_to_fb(r.0 + r.2 - 1, r.1 + r.3 - 1))
        else {
            return;
        };
        let (cx, cy) = (x0 + (x1 - x0) / 2, y0 + (y1 - y0) / 2);
        self.hub.broadcast(&ServerMsg::AgentPointer {
            agent: self.agent_name(),
            x: cx,
            y: cy,
            action: "element".into(),
            rect: Some((x0, y0, x1 - x0 + 1, y1 - y0 + 1)),
        });
    }

    /// The agent is working the computer without the mouse or keyboard
    /// (use_element): others see it as in use all the same.
    fn mark_using(&self) {
        self.hub.usage.agent(&self.agent_name());
        self.hub.in_use_changed();
    }

    /// The others who have used the computer recently (not this agent).
    fn others_in_use(&self) -> Vec<collabvnc_core::collab_wire::InUser> {
        let me = self.agent_name();
        self.hub.usage.snapshot().into_iter().filter(|u| !(u.kind == "agent" && u.name == me)).collect()
    }

    async fn pointer(&self, buttons: u8, x: u16, y: u16, pause_ms: u64) -> Result<()> {
        self.with_input(|i| i.pointer(buttons, x, y))?;
        self.show_pointer(buttons, x, y);
        if pause_ms > 0 {
            tokio::time::sleep(Duration::from_millis(pause_ms)).await;
        }
        Ok(())
    }

    async fn key(&self, down: bool, keysym: u32, pause_ms: u64) -> Result<()> {
        self.with_input(|i| i.key(down, keysym))?;
        if pause_ms > 0 {
            tokio::time::sleep(Duration::from_millis(pause_ms)).await;
        }
        Ok(())
    }

    async fn after(&self, a: &Value, done: String) -> Result<Vec<Value>> {
        if a.get("screenshot_after").and_then(|v| v.as_bool()) == Some(false) {
            return Ok(vec![text(done)]);
        }
        tokio::time::sleep(Duration::from_millis(400)).await; // let the screen react
        let mut v = vec![text(done)];
        let display = self.view.lock().unwrap().and_then(|v| v.display);
        v.extend(self.screenshot(display).await?);
        Ok(v)
    }

    /// The screenshot after an action that has already waited for the screen.
    async fn after_now(&self, a: &Value, done: String) -> Result<Vec<Value>> {
        if a.get("screenshot_after").and_then(|v| v.as_bool()) == Some(false) {
            return Ok(vec![text(done)]);
        }
        let mut v = vec![text(done)];
        let display = self.view.lock().unwrap().and_then(|v| v.display);
        v.extend(self.screenshot(display).await?);
        Ok(v)
    }

    /// find_elements' answer: the controls worth clicking or reading, each
    /// with the screenshot point at its middle.
    fn format_elements(
        &self,
        (title, all): (String, Vec<desktop::Element>),
        query: Option<&str>,
        role: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        // Layout containers: only listed when asked for by role or name.
        const LAYOUT: [&str; 12] = [
            "Pane", "Group", "Custom", "Window", "Separator", "ScrollBar", "Thumb", "TitleBar", "Image", "ToolTip",
            "Header", "Other",
        ];
        const INPUTS: [&str; 6] = ["Edit", "ComboBox", "CheckBox", "RadioButton", "Slider", "Spinner"];
        let q = query.map(str::to_lowercase).filter(|q| !q.is_empty());
        let total = all.len();
        let picked: Vec<&desktop::Element> = all
            .iter()
            .filter(|e| match role {
                Some(r) => e.role.eq_ignore_ascii_case(r),
                None => true,
            })
            .filter(|e| match &q {
                Some(q) => {
                    e.name.to_lowercase().contains(q) || e.value.to_lowercase().contains(q) || e.auto_id.to_lowercase().contains(q)
                }
                None => {
                    role.is_some()
                        || (!LAYOUT.contains(&e.role) && (!e.name.trim().is_empty() || INPUTS.contains(&e.role)))
                }
            })
            .collect();
        let mut t = format!(
            "\"{}\": {} of its {} controls{}. \"at\" is the screenshot point to click.\n",
            crate::clip(&title, 120),
            picked.len().min(limit),
            total,
            match (&q, role) {
                (Some(q), _) => format!(" matching {:?}", q),
                (None, Some(r)) => format!(" of role {}", r),
                _ => String::new(),
            }
        );
        if picked.is_empty() {
            t.push_str(if total <= 1 {
                "It shares no controls: it may run as administrator (then only a server running as administrator can read it), or draw everything itself, like games and remote desktops. Use screenshot and zoom.\n"
            } else {
                "None match; try another query, or none to list them all.\n"
            });
        }
        for e in picked.iter().take(limit) {
            let (x, y, w, h) = self.desk_to_shot(e.rect)?;
            let mut line = format!("{} \"{}\" at ({}, {})", e.role, crate::clip(e.name.trim(), 80), x + w / 2, y + h / 2);
            if !e.value.is_empty() {
                line.push_str(&format!(" value \"{}\"", crate::clip(&e.value, 80)));
            }
            if !e.enabled {
                line.push_str(" [disabled]");
            }
            if e.focused {
                line.push_str(" [has focus]");
            }
            if !e.auto_id.is_empty() && e.name.trim().is_empty() {
                line.push_str(&format!(" id {}", crate::clip(&e.auto_id, 60)));
            }
            t.push_str(&line);
            t.push('\n');
        }
        if picked.len() > limit {
            t.push_str(&format!("... {} more; narrow it with query or role.\n", picked.len() - limit));
        }
        Ok(vec![text(t)])
    }

    /// Ask in the chat and wait for the first person to answer.
    async fn ask_user(&self, question: &str, choices: &[String], timeout: Duration) -> Result<Vec<Value>> {
        let me = self.agent_name();
        let mut rx = self.hub.bcast.subscribe();
        let mut msg = format!("❓ {}", question.trim());
        for (n, c) in choices.iter().enumerate() {
            msg.push_str(&format!("\n  {}) {}", n + 1, c));
        }
        msg.push_str(if choices.is_empty() { "\n(Answer in the chat.)" } else { "\n(Answer in the chat: a number or your own words.)" });
        self.hub.post_chat(CollabChatMsg { id: String::new(), author: me.clone(), text: msg, ts: 0 });
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let line = match tokio::time::timeout_at(deadline, rx.recv()).await {
                Err(_) => {
                    return Ok(vec![text(format!(
                        "Nobody answered within {:.0} s. Carry on with what you can, or ask again.",
                        timeout.as_secs_f64()
                    ))])
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(_)) => return Err(anyhow!("the session's chat closed")),
                Ok(Ok(line)) => line,
            };
            let Ok(ServerMsg::Chat { msg }) = serde_json::from_str::<ServerMsg>(&line) else { continue };
            if msg.author == me {
                continue;
            }
            let answer = msg.text.trim();
            let chosen = answer
                .trim_end_matches([')', '.'])
                .parse::<usize>()
                .ok()
                .and_then(|n| choices.get(n.wrapping_sub(1)).map(|c| (n, c)));
            return Ok(vec![text(match chosen {
                Some((n, c)) => format!("{} answered: {} ({})", msg.author, n, c),
                None => format!("{} answered: {}", msg.author, answer),
            })]);
        }
    }

    /// A tool call, traced with `--mcp-trace`. Batch steps come through here
    /// too, each as its own line after the batch's.
    async fn call(&self, name: &str, a: &Value, peer: &str) -> Result<Vec<Value>> {
        crate::Hub::agent_working(&self.hub, &self.agent_name());
        if !self.tracing() {
            return self.call_tool(name, a, peer).await;
        }
        let ts = now_ms();
        let started = Instant::now();
        let r = self.call_tool(name, a, peer).await;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut line = json!({
            "ts": ts,
            "agent": self.agent_name(),
            "tool": name,
            "args": trace_args(a),
            "ms": (ms * 10.0).round() / 10.0,
            "ok": r.is_ok(),
        });
        match &r {
            Ok(content) => {
                let said: Vec<&str> = content.iter().filter_map(|c| c.get("text").and_then(|t| t.as_str())).collect();
                let said = said.join("\n");
                let images: Vec<&str> = content.iter().filter_map(|c| c.get("data").and_then(|d| d.as_str())).collect();
                line["text_bytes"] = json!(said.len());
                line["text"] = json!(crate::clip(&said, 600));
                line["images"] = json!(images.len());
                line["image_bytes"] = json!(images.iter().map(|d| d.len() * 3 / 4).sum::<usize>());
            }
            Err(e) => line["error"] = json!(crate::clip(&format!("{:#}", e), 600)),
        }
        self.trace_line(line);
        r
    }

    async fn call_tool(&self, name: &str, a: &Value, peer: &str) -> Result<Vec<Value>> {
        let s = |k: &str| a.get(k).and_then(|v| v.as_str());
        let f = |k: &str| a.get(k).and_then(|v| v.as_f64()).ok_or_else(|| anyhow!("{} is required", k));
        let i = |k: &str| a.get(k).and_then(|v| v.as_i64());
        let files_on = || if self.hub.file_transfer { Ok(()) } else { Err(anyhow!("file access is off on this server (--no-file-transfer)")) };
        match name {
            "run_command" => {
                if !self.commands() {
                    return Err(self.commands_off());
                }
                let command = s("command").ok_or_else(|| anyhow!("command is required"))?;
                let who = self.agent_name();
                self.security.audit(&who, peer, &format!("ran (MCP): {}", command));
                self.hub.broadcast(&ServerMsg::CommandNotice {
                    user: who,
                    what: format!("ran a command: {}", crate::clip(command, 200)),
                });
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let timeout = Some(i("timeout_seconds").unwrap_or(120).max(1) as u64);
                let (code, error) = crate::exec::run(&tx, "mcp", command, s("shell"), s("cwd"), timeout).await;
                drop(tx);
                let (mut out, mut err) = (String::new(), String::new());
                while let Some(line) = rx.recv().await {
                    if let Ok(ServerMsg::ExecOutput { stream, data, .. }) = serde_json::from_str(&line) {
                        if stream == "stderr" { err.push_str(&data) } else { out.push_str(&data) }
                    }
                }
                Ok(vec![text(agent::command_report(code, error.as_deref(), &out, &err))])
            }
            "list_directory" => {
                files_on()?;
                let path = s("path").unwrap_or("").to_string();
                let (_, entries, error) = tokio::task::spawn_blocking({
                    let p = path.clone();
                    move || crate::list_dir(&p)
                })
                .await?;
                if let Some(e) = error {
                    return Err(anyhow!(e));
                }
                let shown = if path.is_empty() { crate::home_dir().display().to_string() } else { path };
                let mut t = format!("{}\n", shown);
                for e in entries {
                    if e.is_dir {
                        t.push_str(&format!("  {}/\n", e.name));
                    } else {
                        t.push_str(&format!("  {}  ({} bytes)\n", e.name, e.size));
                    }
                }
                Ok(vec![text(t)])
            }
            "read_file" => {
                files_on()?;
                let path = s("path").ok_or_else(|| anyhow!("path is required"))?.to_string();
                let max = i("max_bytes").unwrap_or(1_000_000).max(1) as u64;
                let base64 = a.get("base64").and_then(|v| v.as_bool()).unwrap_or(false);
                let (first, count) = (i("start_line"), i("line_count"));
                let len = std::fs::metadata(&path).with_context(|| path.clone())?.len();
                // A range of lines can come from a file larger than max.
                if len > max && (base64 || (first.is_none() && count.is_none())) {
                    return Err(anyhow!(
                        "{} is {} bytes, over the {} byte limit (start_line and line_count read part of a text file)",
                        path,
                        len,
                        max
                    ));
                }
                let data = tokio::fs::read(&path).await.with_context(|| path.clone())?;
                if base64 {
                    return Ok(vec![text(base64::engine::general_purpose::STANDARD.encode(&data))]);
                }
                let t = match String::from_utf8(data) {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(vec![text(format!(
                            "{} is {} bytes of binary data (not UTF-8 text); base64: true reads it as base64.",
                            path,
                            e.as_bytes().len()
                        ))])
                    }
                };
                if first.is_none() && count.is_none() {
                    return Ok(vec![text(t)]);
                }
                let start = first.unwrap_or(1).max(1) as usize;
                let n = count.unwrap_or(200).clamp(1, 100_000) as usize;
                let total = t.lines().count();
                let mut out = format!("{} lines {}-{} of {}:\n", path, start, (start + n - 1).min(total), total);
                for (k, l) in t.lines().enumerate().skip(start - 1).take(n) {
                    out.push_str(&format!("{:>6}  {}\n", k + 1, l));
                }
                Ok(vec![text(out)])
            }
            "write_file" => {
                files_on()?;
                let path = s("path").ok_or_else(|| anyhow!("path is required"))?;
                let content = a.get("content").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("content is required"))?;
                let bytes = if a.get("base64").and_then(|v| v.as_bool()).unwrap_or(false) {
                    base64::engine::general_purpose::STANDARD.decode(content.trim()).map_err(|e| anyhow!("content isn't base64: {}", e))?
                } else {
                    content.as_bytes().to_vec()
                };
                if let Some(dir) = Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
                    tokio::fs::create_dir_all(dir).await.with_context(|| dir.display().to_string())?;
                }
                let append = a.get("append").and_then(|v| v.as_bool()).unwrap_or(false);
                if append {
                    let mut f = tokio::fs::OpenOptions::new().create(true).append(true).open(path).await.with_context(|| path.to_string())?;
                    f.write_all(&bytes).await.with_context(|| path.to_string())?;
                } else {
                    tokio::fs::write(path, &bytes).await.with_context(|| path.to_string())?;
                }
                self.security.audit(&self.agent_name(), peer, &format!("wrote (MCP): {}", path));
                Ok(vec![text(format!("{} {} bytes to {}", if append { "added" } else { "wrote" }, bytes.len(), path))])
            }
            "read_chat" => {
                let n = i("count").unwrap_or(20).clamp(1, 500) as usize;
                let store = self.hub.store.lock().unwrap();
                let msgs = &store.chat[store.chat.len().saturating_sub(n)..];
                if msgs.is_empty() {
                    return Ok(vec![text("No chat messages.")]);
                }
                let t: Vec<String> = msgs.iter().map(|m| format!("{}: {}", m.author, m.text)).collect();
                Ok(vec![text(t.join("\n"))])
            }
            "send_chat" => {
                let t = s("text").ok_or_else(|| anyhow!("text is required"))?;
                self.hub.post_chat(CollabChatMsg { id: String::new(), author: self.agent_name(), text: t.to_string(), ts: 0 });
                Ok(vec![text("sent")])
            }
            "screenshot" => self.screenshot(a.get("display").and_then(|v| v.as_u64()).map(|n| n as usize)).await,
            "click" => {
                self.check_input()?;
                let (x, y) = self.map(f("x")?, f("y")?)?;
                let bit = agent::button_bit(s("button").unwrap_or("left"))?;
                self.pointer(0, x, y, 30).await?;
                for _ in 0..i("count").unwrap_or(1).clamp(1, 3) {
                    self.pointer(bit, x, y, 40).await?;
                    self.pointer(0, x, y, 60).await?;
                }
                self.after(a, format!("clicked at ({}, {})", f("x")?, f("y")?)).await
            }
            "move_mouse" => {
                self.check_input()?;
                let (x, y) = self.map(f("x")?, f("y")?)?;
                self.pointer(0, x, y, 0).await?;
                self.after(a, "moved".into()).await
            }
            "drag" => {
                self.check_input()?;
                let bit = agent::button_bit(s("button").unwrap_or("left"))?;
                let (ax, ay) = self.map(f("x1")?, f("y1")?)?;
                let (bx, by) = self.map(f("x2")?, f("y2")?)?;
                self.pointer(0, ax, ay, 30).await?;
                self.pointer(bit, ax, ay, 30).await?;
                for step in 1..=12 {
                    let t = step as f64 / 12.0;
                    let x = (ax as f64 + (bx as f64 - ax as f64) * t).round() as u16;
                    let y = (ay as f64 + (by as f64 - ay as f64) * t).round() as u16;
                    self.pointer(bit, x, y, 25).await?;
                }
                self.pointer(0, bx, by, 0).await?;
                self.after(a, "dragged".into()).await
            }
            "scroll" => {
                self.check_input()?;
                let (x, y) = self.map(f("x")?, f("y")?)?;
                let (dx, dy) = (i("dx").unwrap_or(0), i("dy").unwrap_or(0));
                self.pointer(0, x, y, 0).await?;
                for (bit, n) in [(if dy < 0 { 0x08 } else { 0x10 }, dy), (if dx < 0 { 0x20 } else { 0x40 }, dx)] {
                    for _ in 0..n.unsigned_abs().min(50) {
                        self.pointer(bit, x, y, 10).await?;
                        self.pointer(0, x, y, 10).await?;
                    }
                }
                self.after(a, "scrolled".into()).await
            }
            "type_text" => {
                self.check_input()?;
                let t = s("text").ok_or_else(|| anyhow!("text is required"))?;
                for c in t.chars() {
                    let sym = agent::char_keysym(c);
                    self.key(true, sym, 0).await?;
                    self.key(false, sym, 8).await?;
                }
                self.after(a, "typed".into()).await
            }
            "key" => {
                self.check_input()?;
                let combo = s("keys").ok_or_else(|| anyhow!("keys is required"))?;
                let syms = agent::combo_keysyms(combo)?;
                for &k in &syms {
                    self.key(true, k, 15).await?;
                }
                for &k in syms.iter().rev() {
                    self.key(false, k, 15).await?;
                }
                self.after(a, format!("pressed {}", combo)).await
            }
            "zoom" => self.zoom(f("x")?, f("y")?, f("width")?, f("height")?).await,
            "wait_for_screen" => {
                let done = self.wait_for_screen(a).await?;
                self.after_now(a, done).await
            }
            "list_windows" => {
                let wins = tokio::task::spawn_blocking(desktop::list_windows).await??;
                if wins.is_empty() {
                    return Ok(vec![text("No windows are open.")]);
                }
                let mut t = String::from("Open windows, front to back (at: screenshot pixels):\n");
                for w in wins {
                    let mut flags = Vec::new();
                    if w.foreground {
                        flags.push("in front".to_string());
                    }
                    if w.maximized {
                        flags.push("maximized".to_string());
                    }
                    if w.minimized {
                        flags.push("minimized".to_string());
                    } else {
                        let (x, y, ww, hh) = self.desk_to_shot(w.rect)?;
                        flags.push(format!("at ({}, {}) {}x{}", x, y, ww, hh));
                        if let Some(d) = self.display_of(w.rect) {
                            flags.push(format!("on display {}", d));
                        }
                    }
                    t.push_str(&format!("[{}] \"{}\" ({}) {}\n", w.id, crate::clip(&w.title, 120), w.exe, flags.join(", ")));
                }
                Ok(vec![text(t)])
            }
            "window" => {
                let id = match (i("id"), s("title")) {
                    (Some(id), _) => id,
                    (None, Some(want)) => {
                        let want = want.to_lowercase();
                        let wins = tokio::task::spawn_blocking(desktop::list_windows).await??;
                        wins.iter()
                            .find(|w| w.title.to_lowercase().contains(&want))
                            .map(|w| w.id)
                            .ok_or_else(|| anyhow!("no open window's title contains {:?}; list_windows shows them", want))?
                    }
                    (None, None) => return Err(anyhow!("name the window: id (from list_windows) or title")),
                };
                let action = s("action").unwrap_or("focus").to_string();
                if action != "close" {
                    self.check_input()?;
                }
                if action == "move" {
                    let num = |k: &str| a.get(k).and_then(|v| v.as_f64());
                    let (x, y) = match (num("x"), num("y")) {
                        (Some(x), Some(y)) => {
                            let (dx, dy) = self.shot_to_desk(x, y)?;
                            (Some(dx), Some(dy))
                        }
                        (None, None) => (None, None),
                        _ => return Err(anyhow!("give both x and y, or neither")),
                    };
                    let w = num("width").map(|v| self.shot_len_to_desk(v)).transpose()?;
                    let h = num("height").map(|v| self.shot_len_to_desk(v)).transpose()?;
                    if x.is_none() && w.is_none() && h.is_none() {
                        return Err(anyhow!("move needs x and y and/or width and height (screenshot pixels)"));
                    }
                    let done = tokio::task::spawn_blocking(move || desktop::place_window(id, x, y, w, h)).await??;
                    return self.after(a, done).await;
                }
                let done = tokio::task::spawn_blocking(move || desktop::window_action(id, &action)).await??;
                self.after(a, done).await
            }
            "find_elements" => {
                let window = i("window");
                let found = tokio::time::timeout(
                    Duration::from_secs(30),
                    tokio::task::spawn_blocking(move || desktop::elements(window)),
                )
                .await
                .map_err(|_| anyhow!("the window took over 30 s to describe its controls (is it hung?)"))???;
                self.format_elements(found, s("query"), s("role"), i("limit").unwrap_or(80).clamp(1, 1000) as usize)
            }
            "get_clipboard" => {
                let got = tokio::task::spawn_blocking(|| arboard::Clipboard::new().and_then(|mut c| c.get_text())).await?;
                Ok(vec![text(match got {
                    Ok(t) if !t.is_empty() => t,
                    Ok(_) | Err(arboard::Error::ContentNotAvailable) => {
                        "The clipboard has no text: it's empty, or holds a picture or files.".to_string()
                    }
                    Err(e) => return Err(anyhow!("can't read the clipboard: {}", e)),
                })])
            }
            "set_clipboard" => {
                let t = s("text").ok_or_else(|| anyhow!("text is required"))?.to_string();
                let paste = a.get("paste").and_then(|v| v.as_bool()).unwrap_or(false);
                if paste {
                    self.check_input()?;
                }
                self.screen()?.clipboard.set_text(t.clone(), "an AI agent");
                // The clipboard thread sets it; wait until it has, so a paste
                // doesn't paste what was there before.
                let mut set = false;
                for _ in 0..40 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    let now = tokio::task::spawn_blocking(|| arboard::Clipboard::new().and_then(|mut c| c.get_text()))
                        .await?
                        .unwrap_or_default();
                    if now == t {
                        set = true;
                        break;
                    }
                }
                if !set {
                    return Err(anyhow!("the clipboard didn't take the text (another program may have it open)"));
                }
                if !paste {
                    return Ok(vec![text(format!("put {} characters on the clipboard", t.chars().count()))]);
                }
                let syms = agent::combo_keysyms(if cfg!(target_os = "macos") { "cmd+v" } else { "ctrl+v" })?;
                for &k in &syms {
                    self.key(true, k, 15).await?;
                }
                for &k in syms.iter().rev() {
                    self.key(false, k, 15).await?;
                }
                self.after(a, format!("pasted {} characters", t.chars().count())).await
            }
            "ask_user" => {
                let question = s("question").ok_or_else(|| anyhow!("question is required"))?;
                let choices: Vec<String> = a
                    .get("choices")
                    .and_then(|c| c.as_array())
                    .map(|c| c.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let timeout = Duration::from_secs_f64(a.get("timeout_seconds").and_then(|v| v.as_f64()).unwrap_or(300.0).clamp(5.0, 1800.0));
                self.ask_user(question, &choices, timeout).await
            }
            "batch" => {
                let steps = a.get("steps").and_then(|v| v.as_array()).ok_or_else(|| anyhow!("steps is required"))?;
                if steps.is_empty() {
                    return Err(anyhow!("steps is empty"));
                }
                let mut out: Vec<Value> = Vec::new();
                let mut log: Vec<String> = Vec::new();
                for (n, step) in steps.iter().enumerate() {
                    let tool = step.get("tool").and_then(|t| t.as_str()).unwrap_or("");
                    if tool == "batch" {
                        return Err(anyhow!("step {}: a batch can't hold another batch", n + 1));
                    }
                    let mut args = step.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    if !args.is_object() {
                        return Err(anyhow!("step {} ({}): arguments must be an object", n + 1, tool));
                    }
                    args["screenshot_after"] = json!(false);
                    match Box::pin(self.call(tool, &args, peer)).await {
                        Ok(content) => {
                            let said: Vec<&str> = content.iter().filter_map(|c| c.get("text").and_then(|t| t.as_str())).collect();
                            log.push(format!("{}. {}: {}", n + 1, tool, said.join(" ")));
                            out.extend(content.into_iter().filter(|c| c["type"] == "image"));
                        }
                        Err(e) => {
                            log.push(format!("{}. {}: FAILED: {:#}", n + 1, tool, e));
                            if n + 1 < steps.len() {
                                log.push(format!("(the other {} steps didn't run)", steps.len() - n - 1));
                            }
                            return Err(anyhow!("{}", log.join("\n")));
                        }
                    }
                }
                let mut v = self.after(a, log.join("\n")).await?;
                if !out.is_empty() {
                    v.splice(1..1, out);
                }
                Ok(v)
            }
            "who_is_using" => {
                if !self.hub.usage.enabled() {
                    return Ok(vec![text("This server doesn't track who's using it (--in-use-minutes 0).")]);
                }
                let window = self.hub.usage.window_secs() / 60;
                let others = self.others_in_use();
                Ok(vec![text(if others.is_empty() {
                    format!("Nobody else has used the mouse or keyboard in the last {} min.", window)
                } else {
                    format!(
                        "In use (mouse or keyboard in the last {} min), most recent first: {}.",
                        window,
                        crate::usage::describe(&others)
                    )
                })])
            }
            "server_info" => {
                let displays = self.displays();
                let input = match &self.screen {
                    None => "none (proxy mode)".to_string(),
                    Some(s) if s.view_only => "view only".to_string(),
                    Some(_) => match crate::input::blocker() {
                        None => "view and control".to_string(),
                        Some(why) => format!("view and control, but input is blocked right now: {}", why),
                    },
                };
                Ok(vec![text(format!(
                    "computer: {} ({})\ndisplays: {}\nin use by: {}\ncommands: {}\nfile access: {}\nscreen: {}\nwindows and controls (list_windows, find_elements): {}\npassword: {}\nthis connection: plain HTTP{}",
                    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "?".into()),
                    std::env::consts::OS,
                    if displays.is_empty() {
                        "one".to_string()
                    } else {
                        displays.iter().enumerate().map(|(i, d)| format!("{} = {}x{}", i + 1, d.2, d.3)).collect::<Vec<_>>().join(", ")
                    },
                    {
                        let others = self.others_in_use();
                        if !self.hub.usage.enabled() {
                            "not tracked".to_string()
                        } else if others.is_empty() {
                            "nobody else".to_string()
                        } else {
                            crate::usage::describe(&others)
                        }
                    },
                    if self.commands() { "allowed" } else if self.security.commands { "off (they need a server password)" } else { "off" },
                    if self.hub.file_transfer { "on" } else { "off" },
                    input,
                    if cfg!(windows) { "yes" } else { "not on this system yet" },
                    if self.security.required() { "set (agents and people use it)" } else { "not set" },
                    if self.security.required() { ", with the server's password" } else { ", no password" },
                ))])
            }
            "use_element" => {
                let action = s("action").unwrap_or("invoke").to_string();
                if action != "read" {
                    self.mark_using();
                }
                let (window, index) = (i("window"), i("index").map(|n| n.max(0) as usize));
                let (query, role, value) =
                    (s("query").map(str::to_string), s("role").map(str::to_string), a.get("value").map(|v| match v {
                        Value::String(t) => t.clone(),
                        other => other.to_string(),
                    }));
                let act = action.clone();
                let job = tokio::task::spawn_blocking(move || {
                    desktop::use_element(window, query.as_deref(), role.as_deref(), index, &act, value.as_deref())
                });
                // Pressing a button that opens a modal dialog can keep the call
                // waiting until the dialog closes: don't wait for that.
                let used = match tokio::time::timeout(Duration::from_secs(8), job).await {
                    Ok(r) => r??,
                    Err(_) => {
                        return self
                            .after(a, "did it; the program is still busy (it may have opened a dialog)".into())
                            .await
                    }
                };
                if action != "read" || used.click.is_some() {
                    self.show_element(used.rect);
                }
                if let Some((x, y, w, h)) = used.click {
                    self.check_input()?;
                    let (fx, fy) = self.desk_to_fb(x + w / 2, y + h / 2)?;
                    self.pointer(0, fx, fy, 30).await?;
                    self.pointer(1, fx, fy, 40).await?;
                    self.pointer(0, fx, fy, 60).await?;
                }
                if action == "read" {
                    return Ok(vec![text(used.text)]);
                }
                self.after(a, used.text).await
            }
            "session" => self.session(a),
            name if host::NAMES.contains(&name) => {
                let allow = host::Allow { commands: self.commands(), files: self.hub.file_transfer };
                let (tool, args) = (name.to_string(), a.clone());
                let done = tokio::task::spawn_blocking(move || {
                    let _low = LowPriority::new();
                    host::call(&tool, &args, allow)
                })
                .await??;
                if let Some(did) = &done.did {
                    let who = self.agent_name();
                    self.security.audit(&who, peer, &format!("{} (MCP): {}", name, did));
                    self.hub.broadcast(&ServerMsg::CommandNotice { user: who, what: crate::clip(did, 200) });
                }
                Ok(vec![text(done.text)])
            }
            other => Err(anyhow!("no tool called {}", other)),
        }
    }

    /// The CollabVNC session itself: who's here, and the shared notes.
    fn session(&self, a: &Value) -> Result<Vec<Value>> {
        let s = |k: &str| a.get(k).and_then(|v| v.as_str()).filter(|v| !v.is_empty());
        match s("action").unwrap_or("info") {
            "info" => {
                let people = self.hub.users_vec();
                let store = self.hub.store.lock().unwrap();
                let mut t = format!(
                    "people watching: {}\n",
                    if people.is_empty() { "nobody".to_string() } else { people.join(", ") }
                );
                let agents = self.hub.agents_vec();
                if !agents.is_empty() {
                    t.push_str(&format!("agents working: {}\n", agents.join(", ")));
                }
                t.push_str(&format!("chat messages: {}\nnotes: {}\n", store.chat.len(), store.notes.len()));
                Ok(vec![text(t)])
            }
            "notes" => {
                let store = self.hub.store.lock().unwrap();
                if store.notes.is_empty() {
                    return Ok(vec![text("No notes.")]);
                }
                let t: Vec<String> =
                    store.notes.iter().map(|n| format!("[{}] {}: {}", n.id, n.author, n.text.replace('\n', " / "))).collect();
                Ok(vec![text(t.join("\n"))])
            }
            "add_note" => {
                let body = s("text").ok_or_else(|| anyhow!("text is required"))?;
                let color = match s("color").unwrap_or("yellow").trim_start_matches("note-") {
                    c @ ("yellow" | "mint" | "sky" | "rose" | "violet") => format!("note-{}", c),
                    other => return Err(anyhow!("color {:?}: yellow, mint, sky, rose or violet", other)),
                };
                // Where on the screen, in screenshot pixels (default: top left).
                let num = |k: &str| a.get(k).and_then(|v| v.as_f64());
                let (x, y) = match (num("x"), num("y"), self.screen.is_some()) {
                    (Some(x), Some(y), true) => {
                        let (fx, fy) = self.map(x, y)?;
                        (fx as f32, fy as f32)
                    }
                    _ => {
                        let n = self.hub.store.lock().unwrap().notes.len() as f32;
                        (40.0 + 24.0 * (n % 10.0), 40.0 + 24.0 * (n % 10.0))
                    }
                };
                let note = self.hub.save_note(collabvnc_core::collab_wire::CollabNote {
                    id: String::new(),
                    x,
                    y,
                    w: 0.0,
                    h: 0.0,
                    color,
                    text: body.to_string(),
                    author: self.agent_name(),
                    created_at: 0,
                    updated_at: 0,
                });
                Ok(vec![text(format!("added note {}", note.id))])
            }
            "delete_note" => {
                let id = s("id").ok_or_else(|| anyhow!("id is required (notes lists them)"))?;
                if !self.hub.delete_note(id) {
                    return Err(anyhow!("there's no note {}", id));
                }
                Ok(vec![text("deleted")])
            }
            other => Err(anyhow!("unknown action {:?}: info, notes, add_note or delete_note", other)),
        }
    }
}

/// Every tool this endpoint has: the shared ones, and what the host can do.
fn tools() -> Value {
    let mut list = match agent::server_tools() {
        Value::Array(v) => v,
        _ => unreachable!(),
    };
    list.extend(host::tools());
    Value::Array(list)
}

fn image(jpeg: &[u8]) -> Value {
    json!({
        "type": "image",
        "data": base64::engine::general_purpose::STANDARD.encode(jpeg),
        "mimeType": "image/jpeg"
    })
}

struct Request {
    method: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
    /// The client asked to close after this one.
    close: bool,
}

/// Read one HTTP/1.1 request. `buf` carries bytes between requests. Ok(None)
/// when the connection closed cleanly.
/// Rows of the frame copied out per turn of the lock in [`render`]: about
/// 1 MB on a 4K-wide screen, a fraction of a millisecond.
const BAND_ROWS: u32 = 64;

/// Make a picture of `rect` (framebuffer pixels) of the frame, scaled to fit.
/// The rows it needs are copied out a band at a time, each under the lock for
/// just that copy, and scaled outside it; the whole thing runs at below-normal
/// priority. So the capture and the stream's encoders, which need the same
/// lock and the same CPUs, are never held up for long. Returns the frame's
/// `seq` when reading started (changes after it count as new).
fn render(surface: &Mutex<Surface>, rect: (u32, u32, u32, u32), size_gen: u64) -> Result<(agent::Shot, u64)> {
    let low = LowPriority::new();
    let (rx, ry, rw, rh) = rect;
    let (fw, fh) = surface.lock().unwrap().dims();
    if rw == 0 || rh == 0 || rx + rw > fw as u32 || ry + rh > fh as u32 {
        return Err(anyhow!("no picture yet"));
    }
    let (ow, oh, scale) = agent::fit(rw, rh);
    let ds = agent::Downscaler::new(rw, rh, ow, oh);
    let mut out = vec![0u8; (ow * oh * 3) as usize];
    let mut band = Vec::with_capacity(BAND_ROWS as usize * rw as usize * 4 + rw as usize * 8);
    // Output rows per band: about BAND_ROWS rows in.
    let per_out = rh.div_ceil(oh).max(1);
    let out_rows = (BAND_ROWS / per_out).max(1);
    let mut seq = None;
    let mut oy = 0;
    while oy < oh {
        let oy1 = (oy + out_rows).min(oh);
        let (y0, y1) = ds.src_rows(oy, oy1);
        {
            // At normal priority while holding the lock, so the capture is
            // never left waiting on a thread the scheduler put aside.
            let _normal = low.normal();
            let s = surface.lock().unwrap();
            if s.size_gen() != size_gen {
                return Err(anyhow!("the screen changed size while the picture was taken; take it again"));
            }
            seq.get_or_insert(s.seq());
            let stride = s.width as usize * 4;
            band.clear();
            for y in y0..y1 {
                let start = (ry + y) as usize * stride + rx as usize * 4;
                band.extend_from_slice(&s.rgba[start..start + rw as usize * 4]);
            }
        }
        ds.rows(&band, y0, oy, oy1, &mut out);
        oy = oy1;
    }
    Ok((agent::encode_shot(&out, ow, oh, scale)?, seq.unwrap_or(0)))
}

/// Runs the current thread below normal priority until dropped (Windows),
/// so a screenshot or a host tool never takes CPU from the stream.
struct LowPriority {
    #[cfg(windows)]
    was: i32,
}

impl LowPriority {
    fn new() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            };
            // SAFETY: the current thread's pseudo-handle; no pointers.
            unsafe {
                let t = GetCurrentThread();
                let was = GetThreadPriority(t);
                SetThreadPriority(t, THREAD_PRIORITY_BELOW_NORMAL);
                Self { was }
            }
        }
        #[cfg(not(windows))]
        Self {}
    }
}

impl LowPriority {
    /// Back to the priority it had, until the returned guard is dropped.
    fn normal(&self) -> NormalPriority {
        #[cfg(windows)]
        set_priority(self.was);
        NormalPriority
    }
}

/// See [`LowPriority::normal`].
struct NormalPriority;

impl Drop for NormalPriority {
    fn drop(&mut self) {
        #[cfg(windows)]
        set_priority(windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
    }
}

impl Drop for LowPriority {
    fn drop(&mut self) {
        // The thread goes back to the pool as it came.
        #[cfg(windows)]
        set_priority(self.was);
    }
}

#[cfg(windows)]
fn set_priority(p: i32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: the current thread's pseudo-handle; no pointers.
    unsafe {
        SetThreadPriority(GetCurrentThread(), p);
    }
}

/// Milliseconds since 1970, for the trace.
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A tool's arguments for the trace: long strings (a file's content, text to
/// type) cut short, and a batch's steps left out (each is traced itself).
fn trace_args(a: &Value) -> Value {
    match a {
        Value::String(s) if s.chars().count() > 200 => json!(format!("{}... ({} chars)", crate::clip(s, 200), s.chars().count())),
        Value::Array(v) => Value::Array(v.iter().map(trace_args).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let v = if k == "steps" { json!(v.as_array().map(|s| s.len()).unwrap_or(0)) } else { trace_args(v) };
                    (k.clone(), v)
                })
                .collect(),
        ),
        v => v.clone(),
    }
}

async fn read_request(stream: &mut TcpStream, buf: &mut Vec<u8>) -> Result<Option<Request>> {
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 64 * 1024 {
            return Err(anyhow!("headers too long"));
        }
        let mut chunk = [0u8; 8192];
        let n = match tokio::time::timeout(Duration::from_secs(300), stream.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            _ => return Ok(None),
        };
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let method = first.split_whitespace().next().unwrap_or("").to_string();
    let version = first.split_whitespace().nth(2).unwrap_or("HTTP/1.1");
    let mut headers = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > MAX_BODY {
        return Err(anyhow!("request too large"));
    }
    let mut rest = buf.split_off(head_end + 4);
    while rest.len() < len {
        let mut chunk = vec![0u8; (len - rest.len()).min(1 << 20)];
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        rest.extend_from_slice(&chunk[..n]);
    }
    *buf = rest.split_off(len);
    let conn = headers.get("connection").map(|c| c.to_ascii_lowercase()).unwrap_or_default();
    let close = conn == "close" || (version == "HTTP/1.0" && conn != "keep-alive");
    Ok(Some(Request { method, headers, body: rest, close }))
}

async fn respond(stream: &mut TcpStream, status: u16, ctype: &str, body: &[u8], extra: &[(String, String)]) -> Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n",
        status,
        reason,
        ctype,
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}
