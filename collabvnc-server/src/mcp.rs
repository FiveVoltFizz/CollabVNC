//! The server's built-in MCP endpoint, for AI agents: `http://<host>:8080/mcp`
//! (the browser client's port), MCP's Streamable HTTP transport.
//!
//! An agent connects straight to the server, with no CollabVNC client in
//! between: it runs commands, reads and writes files, chats with the people
//! watching, and sees and controls the screen. Everything runs here, in the
//! server, so a screenshot is a read of the frame the server already has and
//! a click goes straight to the input injector.
//!
//! Off unless the server is started with `--mcp`. Every request needs the
//! bearer token in `<data-dir>/mcp-token.txt` (`--mcp-token` prints it).
//! The endpoint is plain HTTP, like the browser client: use it on a trusted
//! network or a VPN. It never touches the pixel or video streams.

use crate::clipboard::ClipboardBridge;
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
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{info, warn};

const TOKEN_FILE: &str = "mcp-token.txt";
/// Largest request accepted (a write_file of a big text file).
const MAX_BODY: usize = 64 * 1024 * 1024;

/// The token, made the first time.
pub fn token(data_dir: &Path, renew: bool) -> Result<String> {
    let path = data_dir.join(TOKEN_FILE);
    if !renew {
        if let Ok(t) = std::fs::read_to_string(&path) {
            let t = t.trim().to_string();
            if t.len() >= 32 {
                return Ok(t);
            }
        }
    }
    std::fs::create_dir_all(data_dir).with_context(|| format!("cannot create {}", data_dir.display()))?;
    let t = auth::hex(&auth::random_bytes(24));
    std::fs::write(&path, &t).with_context(|| format!("cannot write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(t)
}

/// The screen and input, when this server captures its own screen.
pub struct ScreenParts {
    pub surface: Arc<Mutex<Surface>>,
    pub input: Arc<dyn InputSink>,
    pub view_only: bool,
    pub clipboard: Arc<ClipboardBridge>,
    /// Where the framebuffer sits on the desktop, to place windows and
    /// controls on the screenshot.
    pub mon_pos: Arc<MonitorPos>,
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
    hub: Arc<Hub>,
    security: Arc<Security>,
    token: String,
    screen: Option<ScreenParts>,
    /// The agent's own input connection, so what it holds is its own and is
    /// let go of if it goes.
    input: Mutex<Option<InputClient>>,
    /// Keeps the frame up to date for screenshots (capture skips copying it
    /// while nobody reads it), until the agent stops looking.
    viewer: Mutex<Option<(SurfaceViewer, Instant)>>,
    /// What the latest screenshot showed, which the coordinates an agent
    /// gives are in. None before the first.
    view: Mutex<Option<View>>,
    /// Who's calling (from `initialize`), for the chat and the audit log.
    clients: Mutex<HashMap<String, String>>,
}

impl Mcp {
    pub fn new(hub: Arc<Hub>, security: Arc<Security>, token: String, screen: Option<ScreenParts>) -> Arc<Self> {
        let me = Arc::new(Self {
            hub,
            security,
            token,
            screen,
            input: Mutex::new(None),
            viewer: Mutex::new(None),
            view: Mutex::new(None),
            clients: Mutex::new(HashMap::new()),
        });
        // Stop keeping the frame fresh a minute after the last screen tool.
        let weak = Arc::downgrade(&me);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let Some(m) = weak.upgrade() else { break };
                let mut v = m.viewer.lock().unwrap();
                if v.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(60)) {
                    *v = None;
                }
            }
        });
        me
    }

    fn agent_name(&self) -> String {
        self.clients.lock().unwrap().values().next().cloned().unwrap_or_else(|| "AI agent".into())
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
        let want = format!("Bearer {}", self.token);
        let got = req.headers.get("authorization").map(String::as_str).unwrap_or("");
        let ok = got.len() == want.len() && got.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0;
        if !ok {
            warn!("MCP request from {} refused: no valid token", peer);
            return (
                401,
                "text/plain",
                b"this needs the server's MCP token: Authorization: Bearer <token>".to_vec(),
                vec![("WWW-Authenticate".into(), "Bearer".into())],
            );
        }
        if req.method != "POST" {
            // No server-initiated stream: everything is a reply to a POST.
            return (405, "text/plain", b"POST only".to_vec(), vec![("Allow".into(), "POST".into())]);
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&req.body) else {
            let e = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "not JSON" } });
            return (400, "application/json", e.to_string().into_bytes(), vec![]);
        };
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
                self.clients.lock().unwrap().insert(peer.to_string(), who);
                let version = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18");
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "collabvnc", "version": collabvnc_core::version::label() },
                    "instructions": format!("{}{}", agent::INSTRUCTIONS, agent::SERVER_INSTRUCTIONS),
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": agent::server_tools() })),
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
                    let others = sc.surface.lock().unwrap().viewers() > 0;
                    *v = Some((SurfaceViewer::new(&sc.surface), Instant::now()));
                    !others
                }
            }
        };
        if fresh_start {
            let seq = sc.surface.lock().unwrap().seq();
            for _ in 0..30 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if sc.surface.lock().unwrap().seq() != seq {
                    break;
                }
            }
        }
        Ok(sc)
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
        let (w, h, px) = {
            let s = sc.surface.lock().unwrap();
            (s.width as u32, s.height as u32, s.rgba.clone())
        };
        let r = rect.unwrap_or((0, 0, w, h));
        let shot = tokio::task::spawn_blocking(move || agent::screenshot_of(&px, w, h, r)).await??;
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

    async fn zoom(&self, x: f64, y: f64, w: f64, h: f64) -> Result<Vec<Value>> {
        let sc = self.fresh().await?;
        let v = self.view()?;
        let r = self.map_rect(x, y, w, h)?;
        let (fw, fh, px) = {
            let s = sc.surface.lock().unwrap();
            (s.width as u32, s.height as u32, s.rgba.clone())
        };
        let shot = tokio::task::spawn_blocking(move || agent::screenshot_of(&px, fw, fh, r)).await??;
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

    /// The others who have used the computer recently (not this agent).
    fn others_in_use(&self) -> Vec<collabvnc_core::collab_wire::InUser> {
        let me = self.agent_name();
        self.hub.usage.snapshot().into_iter().filter(|u| !(u.kind == "agent" && u.name == me)).collect()
    }

    async fn pointer(&self, buttons: u8, x: u16, y: u16, pause_ms: u64) -> Result<()> {
        self.with_input(|i| i.pointer(buttons, x, y))?;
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

    async fn call(&self, name: &str, a: &Value, peer: &str) -> Result<Vec<Value>> {
        let s = |k: &str| a.get(k).and_then(|v| v.as_str());
        let f = |k: &str| a.get(k).and_then(|v| v.as_f64()).ok_or_else(|| anyhow!("{} is required", k));
        let i = |k: &str| a.get(k).and_then(|v| v.as_i64());
        let files_on = || if self.hub.file_transfer { Ok(()) } else { Err(anyhow!("file access is off on this server (--no-file-transfer)")) };
        match name {
            "run_command" => {
                if !self.security.commands {
                    return Err(anyhow!(
                        "commands are off on this server: its owner can start it with --allow-commands \
                         (the installer's \"Allow commands\" option)"
                    ));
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
                let (entries, error) = tokio::task::spawn_blocking({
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
                let len = std::fs::metadata(&path).with_context(|| path.clone())?.len();
                if len > max {
                    return Err(anyhow!("{} is {} bytes, over the {} byte limit", path, len, max));
                }
                let data = tokio::fs::read(&path).await.with_context(|| path.clone())?;
                Ok(vec![text(match String::from_utf8(data) {
                    Ok(t) => t,
                    Err(e) => format!("{} is {} bytes of binary data (not UTF-8 text); not shown.", path, e.as_bytes().len()),
                })])
            }
            "write_file" => {
                files_on()?;
                let path = s("path").ok_or_else(|| anyhow!("path is required"))?;
                let content = s("content").ok_or_else(|| anyhow!("content is required"))?;
                if let Some(dir) = Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
                    tokio::fs::create_dir_all(dir).await.with_context(|| dir.display().to_string())?;
                }
                tokio::fs::write(path, content).await.with_context(|| path.to_string())?;
                self.security.audit(&self.agent_name(), peer, &format!("wrote (MCP): {}", path));
                Ok(vec![text(format!("wrote {} bytes to {}", content.len(), path))])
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
                self.screen()?.clipboard.set(t.clone());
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
                    "computer: {} ({})\ndisplays: {}\nin use by: {}\ncommands: {}\nfile access: {}\nscreen: {}\nwindows and controls (list_windows, find_elements): {}\npassword for people: {}\nthis connection: plain HTTP with a token",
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
                    if self.security.commands { "allowed" } else { "off" },
                    if self.hub.file_transfer { "on" } else { "off" },
                    input,
                    if cfg!(windows) { "yes" } else { "not on this system yet" },
                    if self.security.required() { "required" } else { "not set" },
                ))])
            }
            other => Err(anyhow!("no tool called {}", other)),
        }
    }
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
