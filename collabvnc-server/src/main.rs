//! CollabVNC server
//!
//! A standalone binary that runs on the machine being shared. It exposes two
//! endpoints:
//!
//! 1. **VNC server** (default :5900) — by default it captures this machine's
//!    screen (`scrap`/DXGI) and serves it directly over RFB, encoding only the
//!    tiles that changed (Tight). Client pointer/key events drive OS input.
//!    No external VNC server is required. Pass `--upstream <addr>` to instead
//!    run as a zero-parse passthrough proxy in front of an existing VNC server.
//!
//! 2. **Collab hub** (default :5901, i.e. VNC port + 1) — chat, sticky notes and presence,
//!    spoken as newline-delimited JSON (see `collabvnc_core::collab_wire`).
//!    State lives HERE, persisted to disk, so every client that connects —
//!    now or next week — sees the same notes and chat history. Mutations
//!    are pushed to all connected clients instantly.
//!
//! Usage:
//!   collabvnc-server [--listen 0.0.0.0:5900] [--collab 0.0.0.0:5901]
//!                    [--fps 30] [--view-only] [--raw]
//!                    [--upstream <addr>] [--data-dir ./collabvnc-data]

// Screen capture: `scrap` everywhere except macOS, which has its own all-
// hardware pipeline exposing the same API under the same name. Windows has a
// GPU pipeline too (`win`), with `scrap` as its fallback.
#[cfg(not(target_os = "macos"))]
mod capture;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as capture;
#[cfg(windows)]
mod win;
mod announce;
mod desktop;
mod exec;
mod host;
mod mcp;
mod security;
mod usage;
// H.264 framing helpers: used by the macOS and Windows encoders, tested
// everywhere.
#[cfg(any(target_os = "macos", windows, test))]
mod h264;
mod input;
mod web;
// The video WebSocket server, which any encoder feeds. It's reachable on
// macOS and Windows (hardware, always built) or with the `video` feature
// (OpenH264).
#[cfg_attr(not(any(feature = "video", target_os = "macos", windows)), allow(dead_code))]
mod video;
#[cfg(all(feature = "video", not(target_os = "macos")))]
mod video_sw;
// The audio stream: the computer's sound on its own WebSocket (`--audio`).
// Captured on Windows and macOS.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
mod audio;

use anyhow::{Context, Result};
use base64::Engine;
use collabvnc_core::auth;
use collabvnc_core::collab_conn::BoxIo;
use collabvnc_core::collab_wire::{
    ClientMsg, ClipMsg, CollabChatMsg, CollabNote, CollabStroke, FileEntry, MonitorRect, ServerMsg, VideoPresetInfo,
};
use collabvnc_vnc::{serve_vnc, InputSink, NullInput, ServeOpts, Surface};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{error, info, warn};

const MAX_CHAT_HISTORY: usize = 1000;
const PROXY_BUF: usize = 256 * 1024;

/// Virtual-desktop origin of the currently-captured monitor. Capture updates it
/// on each monitor switch; input injection adds it so clicks land on the right
/// monitor (the primary is at 0,0; other monitors are offset).
pub struct MonitorPos {
    pub x: AtomicI32,
    pub y: AtomicI32,
    /// Size of the captured region (the framebuffer). With `x`/`y` this is the
    /// rectangle the framebuffer occupies on the virtual desktop, which clients
    /// use to place their view on the desktop map.
    pub w: AtomicU32,
    pub h: AtomicU32,
    /// True when capturing the entire virtual desktop — input must then always
    /// use absolute virtual-desktop coordinates (never the primary-only path).
    pub unified: AtomicBool,
    /// Framebuffer pixels per desktop unit, as `f64` bits. 1 except on a Retina
    /// Mac, whose desktop is in points but is captured in pixels (2 per point).
    scale: AtomicU64,
}

impl MonitorPos {
    fn new() -> Self {
        Self {
            x: AtomicI32::new(0),
            y: AtomicI32::new(0),
            w: AtomicU32::new(0),
            h: AtomicU32::new(0),
            unified: AtomicBool::new(false),
            scale: AtomicU64::new(1f64.to_bits()),
        }
    }

    pub fn scale(&self) -> f64 {
        f64::from_bits(self.scale.load(Ordering::Relaxed))
    }

    // Only the macOS capture captures at a scale other than 1.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn set_scale(&self, scale: f64) {
        self.scale.store(scale.to_bits(), Ordering::Relaxed);
    }

    /// The captured region as a desktop rectangle, or `None` before the first
    /// capture has sized it.
    pub fn rect(&self) -> Option<MonitorRect> {
        let (w, h) = (
            self.w.load(Ordering::Relaxed),
            self.h.load(Ordering::Relaxed),
        );
        if w == 0 || h == 0 {
            return None;
        }
        Some(MonitorRect {
            x: self.x.load(Ordering::Relaxed),
            y: self.y.load(Ordering::Relaxed),
            w,
            h,
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    notes: Vec<CollabNote>,
    chat: Vec<CollabChatMsg>,
    #[serde(default)]
    strokes: Vec<CollabStroke>,
}

const MAX_STROKES: usize = 4000;

struct Hub {
    store: Mutex<Store>,
    users: Mutex<HashMap<u64, String>>,
    /// Pre-serialized ServerMsg lines fan out to every client writer.
    bcast: broadcast::Sender<String>,
    next_cid: AtomicU64,
    data_path: PathBuf,
    /// When false, all file-transfer requests are rejected.
    file_transfer: bool,
    /// Shared capture-display index (same Arc the capture thread reads). Clients
    /// can switch it via MonitorSelect. `monitor_count` is 0 in proxy mode
    /// (no local capture → display switching unavailable).
    monitor: Arc<AtomicUsize>,
    monitor_count: usize,
    /// Where the framebuffer sits on the virtual desktop. `None` in proxy mode
    /// (nothing is captured locally, so there's no desktop geometry to report).
    mon_pos: Option<Arc<MonitorPos>>,
    /// The login, TLS and whether commands are allowed.
    security: Arc<security::Security>,
    /// Who has used the mouse or keyboard recently.
    usage: Arc<usage::Usage>,
    /// AI agents working through MCP, and when each last called a tool.
    agents: Mutex<HashMap<String, std::time::Instant>>,
    /// The audio stream's port, once it's listening; 0 while there's none.
    audio_port: AtomicU32,
    /// Whether MCP's endpoint for AI agents answers (switchable live).
    mcp: Arc<mcp::McpSwitch>,
    /// This computer's clipboard, for copying pictures and files. Never set in
    /// proxy mode: the clipboard is the upstream server's.
    clip: std::sync::OnceLock<ClipHost>,
}

struct ClipHost {
    engine: Arc<collabvnc_clip::Engine>,
    view_only: bool,
}

/// An agent counts as working (shown with the people connected) until it has
/// called no tool for this long.
const AGENT_IDLE: std::time::Duration = std::time::Duration::from_secs(60);

/// Raw bytes per download chunk (base64 inflates this ~33% on the wire).
const FILE_CHUNK: usize = 64 * 1024;

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Every attached display's rectangle on the virtual desktop. Empty when the
/// platform can't report geometry (only Windows does today) — clients then draw
/// the captured framebuffer as the whole desktop.
pub fn desktop_layout() -> Vec<MonitorRect> {
    capture::layout()
        .into_iter()
        .map(|(x, y, w, h)| MonitorRect { x, y, w: w as u32, h: h as u32 })
        .collect()
}

fn to_line(msg: &ServerMsg) -> String {
    let mut s = serde_json::to_string(msg).unwrap_or_else(|_| "{}".to_string());
    s.push('\n');
    s
}

impl Hub {
    fn new(
        data_path: PathBuf,
        file_transfer: bool,
        monitor: Arc<AtomicUsize>,
        monitor_count: usize,
        mon_pos: Option<Arc<MonitorPos>>,
        security: Arc<security::Security>,
        usage: Arc<usage::Usage>,
        mcp: Arc<mcp::McpSwitch>,
    ) -> Self {
        let store = match std::fs::read(&data_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => Store::default(),
        };
        let (bcast, _) = broadcast::channel(512);
        Self {
            store: Mutex::new(store),
            users: Mutex::new(HashMap::new()),
            bcast,
            next_cid: AtomicU64::new(1),
            data_path,
            file_transfer,
            monitor,
            monitor_count,
            mon_pos,
            security,
            usage,
            agents: Mutex::new(HashMap::new()),
            audio_port: AtomicU32::new(0),
            mcp,
            clip: std::sync::OnceLock::new(),
        }
    }

    /// Start copying pictures and files with a viewer that says it can. As
    /// with text, a view-only server takes nothing. Files need file transfer.
    fn clip_peer(&self, who: String, ptx: &mpsc::UnboundedSender<String>) -> Option<Arc<collabvnc_clip::Peer>> {
        let c = self.clip.get()?;
        let policy = collabvnc_clip::Policy {
            send_pictures: true,
            send_files: self.file_transfer,
            take_pictures: !c.view_only,
            take_files: self.file_transfer && !c.view_only,
            want_log: false,
            show_log: true,
        };
        let ptx = ptx.clone();
        Some(collabvnc_clip::Peer::new(
            c.engine.clone(),
            &who.clone(),
            policy,
            true,
            Box::new(move |msg| {
                let _ = ptx.send(to_line(&ServerMsg::Clip { msg }));
            }),
            Box::new(move |e| {
                if e.phase != "copying" {
                    info!(
                        "clipboard: {} {} {}: {} ({} bytes){}",
                        e.phase,
                        if e.incoming { "from" } else { "to" },
                        who,
                        e.name,
                        e.size,
                        e.error.map(|e| format!(": {}", e)).unwrap_or_default()
                    );
                }
            }),
        ))
    }

    /// Add a chat message (stamped, saved) and send it to everyone.
    fn post_chat(&self, mut msg: CollabChatMsg) {
        if msg.text.trim().is_empty() {
            return;
        }
        if msg.id.is_empty() {
            msg.id = uuid::Uuid::new_v4().to_string();
        }
        msg.ts = now_ts();
        msg.text.truncate(4000);
        {
            let mut store = self.store.lock().unwrap();
            store.chat.push(msg.clone());
            let len = store.chat.len();
            if len > MAX_CHAT_HISTORY {
                store.chat.drain(0..len - MAX_CHAT_HISTORY);
            }
        }
        self.save();
        self.broadcast(&ServerMsg::Chat { msg });
    }

    /// Add a note (no id yet) or change one, save it and show it to everyone.
    fn save_note(&self, mut note: CollabNote) -> CollabNote {
        let now = now_ts();
        note.updated_at = now;
        note.text.truncate(4000);
        {
            let mut store = self.store.lock().unwrap();
            if note.id.is_empty() {
                note.id = uuid::Uuid::new_v4().to_string();
                note.created_at = now;
                store.notes.push(note.clone());
            } else if let Some(existing) = store.notes.iter_mut().find(|n| n.id == note.id) {
                note.created_at = existing.created_at;
                *existing = note.clone();
            } else {
                if note.created_at == 0 {
                    note.created_at = now;
                }
                store.notes.push(note.clone());
            }
        }
        self.save();
        self.broadcast(&ServerMsg::Note { note: note.clone() });
        note
    }

    /// Remove a note; false when there's none with that id.
    fn delete_note(&self, id: &str) -> bool {
        let found = {
            let mut store = self.store.lock().unwrap();
            let before = store.notes.len();
            store.notes.retain(|n| n.id != id);
            store.notes.len() != before
        };
        self.save();
        self.broadcast(&ServerMsg::NoteDeleted { id: id.to_string() });
        found
    }

    /// Tell everyone when who's using the computer changed.
    fn in_use_changed(&self) {
        if let Some(users) = self.usage.changed() {
            if users.is_empty() {
                info!("in use: nobody now");
            } else {
                info!("in use: {}", usage::describe(&users));
            }
            self.broadcast(&ServerMsg::InUse { users, window_secs: self.usage.window_secs() });
        }
    }

    /// The name a client introduced itself with.
    fn name_of(&self, cid: u64) -> String {
        self.users.lock().unwrap().get(&cid).cloned().unwrap_or_else(|| "Guest".to_string())
    }

    /// Current display selection as advertised to clients (65535 = entire
    /// desktop), plus the desktop's geometry: every display's rectangle and the
    /// rectangle the framebuffer currently covers. Clients draw those as a map
    /// of the host desktop with the shared region marked.
    fn video_settings_msg(&self, by: Option<String>) -> ServerMsg {
        let t = video::tuning();
        ServerMsg::VideoSettings {
            presets: video::PRESETS
                .iter()
                .enumerate()
                .map(|(i, p)| VideoPresetInfo {
                    id: p.id.into(),
                    label: p.label.into(),
                    fps: t.fps_of(i),
                    hint: p.hint.into(),
                })
                .collect(),
            current: t.preset() as u32,
            by,
        }
    }

    fn monitors_msg(&self) -> ServerMsg {
        ServerMsg::Monitors {
            count: self.monitor_count as u32,
            current: self.monitor.load(Ordering::Relaxed) as u32,
            layout: desktop_layout(),
            captured: self.mon_pos.as_ref().and_then(|p| p.rect()),
            // Proxy mode has no mon_pos: the screen belongs to the upstream
            // server, whose OS we don't know.
            host_os: self.mon_pos.as_ref().map(|_| std::env::consts::OS.to_string()),
        }
    }

    fn save(&self) {
        let bytes = {
            let store = self.store.lock().unwrap();
            serde_json::to_vec_pretty(&*store).unwrap_or_default()
        };
        if let Some(parent) = self.data_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&self.data_path, bytes) {
            error!("failed to persist collab store: {}", e);
        }
    }

    fn users_vec(&self) -> Vec<String> {
        let mut v: Vec<String> = self.users.lock().unwrap().values().cloned().collect();
        v.sort();
        v
    }

    fn sync_line(&self) -> String {
        let store = self.store.lock().unwrap();
        to_line(&ServerMsg::Sync {
            notes: store.notes.clone(),
            chat: store.chat.clone(),
            users: self.users_vec(),
            strokes: store.strokes.clone(),
            agents: self.agents_vec(),
        })
    }

    /// The agents working now, by name.
    fn agents_vec(&self) -> Vec<String> {
        let mut v: Vec<String> = self.agents.lock().unwrap().keys().cloned().collect();
        v.sort();
        v
    }

    fn presence_msg(&self) -> ServerMsg {
        ServerMsg::Presence { users: self.users_vec(), agents: self.agents_vec() }
    }

    /// An agent called a tool: show it as connected while it keeps working.
    /// One timer runs while any agent is shown, to drop it when it goes
    /// quiet; with no agent working, nothing runs.
    fn agent_working(hub: &Arc<Hub>, name: &str) {
        let (new, first) = {
            let mut a = hub.agents.lock().unwrap();
            let first = a.is_empty();
            (a.insert(name.to_string(), std::time::Instant::now()).is_none(), first)
        };
        if !new {
            return;
        }
        hub.broadcast(&hub.presence_msg());
        if !first {
            return; // the timer is running
        }
        let weak = Arc::downgrade(hub);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let Some(hub) = weak.upgrade() else { break };
                let (gone, empty) = {
                    let mut a = hub.agents.lock().unwrap();
                    let before = a.len();
                    a.retain(|_, at| at.elapsed() < AGENT_IDLE);
                    (a.len() != before, a.is_empty())
                };
                if gone {
                    hub.broadcast(&hub.presence_msg());
                }
                if empty {
                    break;
                }
            }
        });
    }

    fn broadcast(&self, msg: &ServerMsg) {
        let _ = self.bcast.send(to_line(msg));
    }
}

/// Accept a collab connection: TLS if the client opens with a TLS hello (new
/// clients do at once), plain text if it waits for the server to speak first
/// (older clients, and the browser bridge on this computer).
async fn accept_collab(stream: TcpStream, peer: SocketAddr, hub: Arc<Hub>) -> Result<()> {
    stream.set_nodelay(true).ok();
    // A viewer on this very computer: the clipboard is already the same one,
    // and copying it onto itself would never end.
    let same = stream.local_addr().is_ok_and(|a| a.ip() == peer.ip()) && !collabvnc_clip::is_fake();
    let mut first = [0u8; 1];
    let hello = tokio::time::timeout(std::time::Duration::from_millis(400), stream.peek(&mut first)).await;
    let wants_tls = matches!(hello, Ok(Ok(1))) && first[0] == 0x16;
    let io: BoxIo = match (&hub.security.tls, wants_tls) {
        (Some(acceptor), true) => {
            let tls = tokio::time::timeout(std::time::Duration::from_secs(10), acceptor.accept(stream))
                .await
                .map_err(|_| anyhow::anyhow!("TLS handshake timeout"))??;
            Box::new(tls)
        }
        // No TLS here: the client's hello reads as a line of garbage and is
        // skipped, and it falls back to plain text when it gets a Sync.
        _ => Box::new(stream),
    };
    handle_collab_client(io, peer, wants_tls && hub.security.tls.is_some(), same, hub).await
}

async fn write_line<W: tokio::io::AsyncWrite + Unpin>(w: &mut W, msg: &ServerMsg) -> Result<()> {
    w.write_all(to_line(msg).as_bytes()).await?;
    w.flush().await?;
    Ok(())
}

/// The login, when the server has a password. Ok(true): let in.
async fn collab_login<R, W>(
    lines: &mut tokio::io::Lines<BufReader<R>>,
    writer: &mut W,
    hub: &Hub,
    tls: bool,
    peer: SocketAddr,
) -> Result<bool>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let gate = &hub.security.gate;
    let Some(login) = &gate.login else { return Ok(true) };
    if !tls && !peer.ip().is_loopback() {
        warn!("collab client {} refused: no encryption (an older client?)", peer);
        let reason = "this server needs an encrypted connection: update CollabVNC".to_string();
        write_line(writer, &ServerMsg::AuthFailed { reason }).await?;
        return Ok(false);
    }
    let challenge = auth::random_bytes(16);
    write_line(
        writer,
        &ServerMsg::AuthRequired {
            salt: login.salt.clone(),
            iterations: login.iterations,
            challenge: auth::hex(&challenge),
        },
    )
    .await?;
    // Two minutes: a browser asks its person for the password first.
    let mut ip = peer.ip();
    let proof = loop {
        let line = match tokio::time::timeout(std::time::Duration::from_secs(120), lines.next_line()).await {
            Ok(Ok(Some(l))) => l,
            _ => return Ok(false),
        };
        match serde_json::from_str::<ClientMsg>(&line) {
            Ok(ClientMsg::Via { peer: via }) if peer.ip().is_loopback() => {
                if let Ok(a) = via.parse::<SocketAddr>() {
                    ip = a.ip();
                }
            }
            Ok(ClientMsg::Auth { proof }) => break proof,
            _ => return Ok(false),
        }
    };
    if gate.locked_out(ip) {
        let reason = "too many wrong passwords; try again in a minute".to_string();
        write_line(writer, &ServerMsg::AuthFailed { reason }).await?;
        return Ok(false);
    }
    if !gate.check(&challenge, &auth::unhex(&proof).unwrap_or_default()) {
        gate.record_failure(ip);
        warn!("collab login from {} failed: wrong password", ip);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        write_line(writer, &ServerMsg::AuthFailed { reason: "wrong password".to_string() }).await?;
        return Ok(false);
    }
    write_line(writer, &ServerMsg::AuthOk { ticket: hub.security.ticket.clone() }).await?;
    Ok(true)
}

/// One connected collab client.
async fn handle_collab_client(io: BoxIo, peer_addr: SocketAddr, tls: bool, same: bool, hub: Arc<Hub>) -> Result<()> {
    let peer = peer_addr.to_string();
    let (read_half, mut writer) = tokio::io::split(io);
    let mut lines = BufReader::new(read_half).lines();

    if !collab_login(&mut lines, &mut writer, &hub, tls, peer_addr).await? {
        return Ok(());
    }

    let cid = hub.next_cid.fetch_add(1, Ordering::Relaxed);
    info!(
        "collab client connected: {} (cid {}{})",
        peer,
        cid,
        if tls { ", encrypted" } else { "" }
    );

    // The writer task merges two feeds: a personal channel (sync replies)
    // and the hub broadcast.
    let (ptx, mut prx) = mpsc::unbounded_channel::<String>();
    let mut brx = hub.bcast.subscribe();

    // Protocol signature: a Sync line is always sent first.
    let _ = ptx.send(hub.sync_line());
    // Advertise the available capture displays + current selection.
    let _ = ptx.send(to_line(&hub.monitors_msg()));
    // And what else this server offers.
    let _ = ptx.send(to_line(&ServerMsg::Features {
        login: hub.security.required(),
        tls,
        commands: hub.security.viewer_commands(),
        file_transfer: hub.file_transfer,
        client_id: Some(cid),
        in_use_secs: hub.usage.window_secs(),
        audio_port: match hub.audio_port.load(Ordering::Relaxed) {
            0 => None,
            p => Some(p as u16),
        },
        mcp: hub.mcp.is_available().then(|| hub.mcp.is_on()),
        // Whoever got in: with a password that's someone who logged in, and
        // without one agents need nothing either, so nobody is kept out.
        mcp_switch: hub.mcp.is_available(),
    }));
    // The picture setting, where this server captures its own screen.
    if hub.monitor_count > 0 {
        let _ = ptx.send(to_line(&hub.video_settings_msg(None)));
    }
    // Who's using the computer right now, so a newcomer knows before touching it.
    if hub.usage.enabled() {
        let _ = ptx.send(to_line(&ServerMsg::InUse { users: hub.usage.snapshot(), window_secs: hub.usage.window_secs() }));
    }
    // Commands and terminals this connection starts; stopped when it closes.
    let mut jobs = exec::Jobs::default();
    // Pictures and files on the clipboard, once this client says it can.
    let mut clip_peer: Option<Arc<collabvnc_clip::Peer>> = None;

    let hub_for_writer = hub.clone();
    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                p = prx.recv() => match p {
                    Some(line) => {
                        if writer.write_all(line.as_bytes()).await.is_err() { break; }
                    }
                    None => break,
                },
                b = brx.recv() => match b {
                    Ok(line) => {
                        if writer.write_all(line.as_bytes()).await.is_err() { break; }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        // Slow client — resync rather than dropping updates.
                        warn!("collab client lagged {} messages; resyncing", n);
                        let line = hub_for_writer.sync_line();
                        if writer.write_all(line.as_bytes()).await.is_err() { break; }
                    }
                    Err(_) => break,
                },
            }
        }
    });

    // In-progress uploads owned by THIS connection (transfer_id → file + dest).
    let mut uploads: HashMap<String, (std::fs::File, PathBuf)> = HashMap::new();
    let b64 = base64::engine::general_purpose::STANDARD;
    let file_done = |ptx: &mpsc::UnboundedSender<String>, id: &str, ok: bool, path: String, err: Option<String>| {
        let _ = ptx.send(to_line(&ServerMsg::FileComplete {
            transfer_id: id.to_string(),
            ok,
            path,
            error: err,
        }));
    };

    while let Ok(Some(line)) = lines.next_line().await {
        let msg = match serde_json::from_str::<ClientMsg>(&line) {
            Ok(m) => m,
            Err(_) => continue, // tolerate garbage lines
        };

        match msg {
            ClientMsg::Hello { name } => {
                let name = if name.trim().is_empty() { "Guest".to_string() } else { name };
                hub.users.lock().unwrap().insert(cid, name);
                hub.broadcast(&hub.presence_msg());
            }
            ClientMsg::Chat { msg } => hub.post_chat(msg),
            ClientMsg::NoteSave { note } => {
                hub.save_note(note);
            }
            ClientMsg::NoteDelete { id } => {
                hub.delete_note(&id);
            }
            ClientMsg::StrokeAdd { mut stroke } => {
                if stroke.points.is_empty() {
                    continue;
                }
                if stroke.id.is_empty() {
                    stroke.id = uuid::Uuid::new_v4().to_string();
                }
                stroke.created_at = now_ts();
                {
                    let mut store = hub.store.lock().unwrap();
                    store.strokes.push(stroke.clone());
                    let len = store.strokes.len();
                    if len > MAX_STROKES {
                        store.strokes.drain(0..len - MAX_STROKES);
                    }
                }
                hub.save();
                hub.broadcast(&ServerMsg::Stroke { stroke });
            }
            ClientMsg::StrokeClear => {
                {
                    let mut store = hub.store.lock().unwrap();
                    store.strokes.clear();
                }
                hub.save();
                hub.broadcast(&ServerMsg::StrokesCleared);
            }
            ClientMsg::Sync => {
                let _ = ptx.send(hub.sync_line());
            }
            ClientMsg::SetVideoPreset { index } => {
                // The host's setting, for everyone: the capture threads pick
                // it up and restart the encoder at the new rate and bitrate.
                if hub.monitor_count > 0 && video::tuning().set(index as usize) {
                    let who = hub.name_of(cid);
                    let p = &video::PRESETS[index as usize];
                    info!("{} set the picture to {} (up to {} fps)", who, p.label, video::tuning().fps());
                    hub.broadcast(&hub.video_settings_msg(Some(who)));
                }
            }
            ClientMsg::SetMcp { on } => {
                // The host's, for everyone, from anyone who got in (on a
                // server with a password, that means they logged in).
                if hub.mcp.is_available() {
                    let who = hub.name_of(cid);
                    if hub.mcp.set(on) {
                        info!("{} turned MCP for AI agents {}", who, if on { "on" } else { "off" });
                        hub.broadcast(&ServerMsg::CommandNotice {
                            user: who.clone(),
                            what: format!("turned AI agent access (MCP) {}", if on { "on" } else { "off" }),
                        });
                    }
                    hub.broadcast(&ServerMsg::McpState { on: hub.mcp.is_on(), by: Some(who) });
                } else {
                    let _ = ptx.send(to_line(&ServerMsg::McpState { on: hub.mcp.is_on(), by: None }));
                }
            }
            ClientMsg::MonitorSelect { index } => {
                // Only meaningful when this server does its own capture.
                if hub.monitor_count > 0 {
                    // index maps 1:1 to the capture index; 65535 == UNIFIED.
                    hub.monitor.store(index as usize, Ordering::Relaxed);
                    hub.broadcast(&hub.monitors_msg());
                }
            }

            // ---- File transfer (point-to-point: this client ⇄ host fs) ----
            ClientMsg::FileListReq { req_id, path } => {
                let (path, entries, error) = if !hub.file_transfer {
                    (path, vec![], Some("file transfer is turned off on this computer".to_string()))
                } else {
                    list_dir(&path)
                };
                let _ = ptx.send(to_line(&ServerMsg::FileListResp {
                    req_id,
                    path,
                    entries,
                    error,
                }));
            }
            ClientMsg::FileGet { transfer_id, path } => {
                if !hub.file_transfer {
                    file_done(&ptx, &transfer_id, false, String::new(), Some("file transfer disabled".into()));
                    continue;
                }
                // Stream the file off the blocking pool so the hub loop never stalls.
                let ptx_dl = ptx.clone();
                info!("file download requested: {} (cid {})", path, cid);
                tokio::task::spawn_blocking(move || stream_file_out(&ptx_dl, &transfer_id, &path));
            }
            ClientMsg::FileSendBegin { transfer_id, dest_path, name, size } => {
                if !hub.file_transfer {
                    file_done(&ptx, &transfer_id, false, String::new(), Some("file transfer disabled".into()));
                    continue;
                }
                // SECURITY: dest_path is written verbatim — arbitrary host path,
                // by configuration. The hub has no authentication.
                let target = resolve_dest(&dest_path, &name);
                warn!("file upload → host path: {} ({} bytes, cid {})", target.display(), size, cid);
                if let Some(parent) = target.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::File::create(&target) {
                    Ok(f) => { uploads.insert(transfer_id, (f, target)); }
                    Err(e) => file_done(&ptx, &transfer_id, false, String::new(), Some(format!("create failed: {}", e))),
                }
            }
            ClientMsg::FileSendChunk { transfer_id, data } => {
                if !uploads.contains_key(&transfer_id) {
                    continue; // unknown / already-aborted transfer
                }
                // Borrow the file only long enough to write; resolve any error
                // afterwards so we never hold the &mut across `uploads.remove`.
                let err: Option<String> = match b64.decode(data.as_bytes()) {
                    Ok(bytes) => uploads
                        .get_mut(&transfer_id)
                        .unwrap()
                        .0
                        .write_all(&bytes)
                        .err()
                        .map(|e| format!("write failed: {}", e)),
                    Err(_) => Some("bad chunk encoding".to_string()),
                };
                if let Some(msg) = err {
                    uploads.remove(&transfer_id);
                    file_done(&ptx, &transfer_id, false, String::new(), Some(msg));
                }
            }
            ClientMsg::FileSendEnd { transfer_id } => {
                if let Some((mut f, target)) = uploads.remove(&transfer_id) {
                    let res = f.flush();
                    drop(f);
                    match res {
                        Ok(()) => {
                            let abs = std::fs::canonicalize(&target).unwrap_or(target);
                            file_done(&ptx, &transfer_id, true, abs.display().to_string(), None);
                        }
                        Err(e) => file_done(&ptx, &transfer_id, false, String::new(), Some(format!("flush failed: {}", e))),
                    }
                }
            }
            ClientMsg::FileCancel { transfer_id } => {
                uploads.remove(&transfer_id); // drop the handle; partial file remains
            }

            // ---- Pictures and files on the clipboard ----
            ClientMsg::Clip { msg } => {
                let hello = clip_peer.is_none() && matches!(msg, ClipMsg::Hello { .. });
                if hello && !same {
                    clip_peer = hub.clip_peer(hub.name_of(cid), &ptx);
                }
                if let Some(p) = &clip_peer {
                    p.handle(msg);
                    if hello {
                        p.hello();
                    }
                }
            }

            // Only answered before the login; harmless after it.
            ClientMsg::Auth { .. } | ClientMsg::Via { .. } => {}

            // ---- Commands and terminals on the host ----
            ClientMsg::ExecStart { req_id, command, shell, cwd, timeout_secs } => {
                if !hub.security.viewer_commands() {
                    let _ = ptx.send(to_line(&ServerMsg::ExecExit { req_id, code: None, error: Some(COMMANDS_OFF.into()) }));
                    continue;
                }
                let who = hub.name_of(cid);
                hub.security.audit(&who, &peer, &format!("ran: {}", command));
                hub.broadcast(&ServerMsg::CommandNotice { user: who, what: format!("ran a command: {}", clip(&command, 200)) });
                jobs.start_command(&ptx, req_id, command, shell, cwd, timeout_secs);
            }
            ClientMsg::ExecCancel { req_id } => jobs.cancel_command(&ptx, &req_id),
            ClientMsg::TermOpen { term_id, cols, rows, shell } => {
                if !hub.security.viewer_commands() {
                    let _ = ptx.send(to_line(&ServerMsg::TermExit { term_id, code: None, error: Some(COMMANDS_OFF.into()) }));
                    continue;
                }
                let who = hub.name_of(cid);
                hub.security.audit(&who, &peer, "opened a terminal");
                hub.broadcast(&ServerMsg::CommandNotice { user: who, what: "opened a terminal".into() });
                if let Err(e) = jobs.open_terminal(&ptx, term_id.clone(), cols, rows, shell) {
                    let _ = ptx.send(to_line(&ServerMsg::TermExit { term_id, code: None, error: Some(e) }));
                }
            }
            ClientMsg::TermInput { term_id, data } => jobs.terminal_input(&term_id, &data),
            ClientMsg::TermResize { term_id, cols, rows } => jobs.resize_terminal(&term_id, cols, rows),
            ClientMsg::TermClose { term_id } => jobs.close_terminal(&term_id),
            ClientMsg::Activity => {
                hub.usage.viewer(cid, &hub.name_of(cid));
                hub.in_use_changed();
            }
            ClientMsg::WhoIsUsing => {
                let _ = ptx.send(to_line(&ServerMsg::InUse { users: hub.usage.snapshot(), window_secs: hub.usage.window_secs() }));
            }
        }
    }

    // Disconnect cleanup
    jobs.stop_all();
    if let Some(p) = clip_peer {
        p.cancel();
    }
    let left = hub.users.lock().unwrap().remove(&cid);
    if left.is_some() {
        hub.broadcast(&hub.presence_msg());
    }
    hub.usage.forget_viewer(cid);
    hub.in_use_changed();
    writer_task.abort();
    info!("collab client disconnected: {} (cid {})", peer, cid);
    Ok(())
}

const COMMANDS_OFF: &str =
    "commands are off on this server (it needs a password and --allow-commands)";

/// `s`, cut to at most `n` characters.
fn clip(s: &str, n: usize) -> String {
    let one_line = s.replace(['\r', '\n'], " ");
    match one_line.char_indices().nth(n) {
        Some((i, _)) => format!("{}...", &one_line[..i]),
        None => one_line,
    }
}

/// Resolve the upload destination. An absolute `dest_path` is used verbatim;
/// an empty `dest_path` falls back to the host home dir joined with `name`;
/// a relative `dest_path` is taken relative to the server's CWD.
fn resolve_dest(dest_path: &str, name: &str) -> PathBuf {
    if dest_path.is_empty() {
        return home_dir().join(name);
    }
    let p = PathBuf::from(dest_path);
    // If a directory was given, drop the original file name inside it.
    if dest_path.ends_with('/') || dest_path.ends_with('\\') || p.is_dir() {
        p.join(name)
    } else {
        p
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// List a host directory (empty path → host home). Returns (entries, error).
/// A folder's entries, and the folder's own path (the home folder's, for an
/// empty `path`), so a client can show where it is.
fn list_dir(path: &str) -> (String, Vec<FileEntry>, Option<String>) {
    let dir = if path.is_empty() { home_dir() } else { PathBuf::from(path) };
    let shown = dir.to_string_lossy().to_string();
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) => return (shown, vec![], Some(format!("{}: {}", dir.display(), e))),
    };
    let mut entries: Vec<FileEntry> = Vec::new();
    for ent in rd.flatten() {
        let meta = ent.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        entries.push(FileEntry {
            name: ent.file_name().to_string_lossy().to_string(),
            path: ent.path().to_string_lossy().to_string(),
            is_dir,
            size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
            modified: meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64),
        });
    }
    // Directories first, then alphabetical (case-insensitive).
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    (shown, entries, None)
}

/// Blocking: read a host file and stream it to one client via its personal
/// channel as FileInfo → FileChunk* → FileComplete.
fn stream_file_out(ptx: &mpsc::UnboundedSender<String>, transfer_id: &str, path: &str) {
    use std::io::Read;
    let b64 = base64::engine::general_purpose::STANDARD;

    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            let _ = ptx.send(to_line(&ServerMsg::FileComplete {
                transfer_id: transfer_id.to_string(),
                ok: false,
                path: String::new(),
                error: Some(format!("open failed: {}", e)),
            }));
            return;
        }
    };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let name = std::path::Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".to_string());

    if ptx
        .send(to_line(&ServerMsg::FileInfo {
            transfer_id: transfer_id.to_string(),
            name,
            size,
        }))
        .is_err()
    {
        return; // client gone
    }

    let mut buf = vec![0u8; FILE_CHUNK];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let data = b64.encode(&buf[..n]);
                if ptx
                    .send(to_line(&ServerMsg::FileChunk {
                        transfer_id: transfer_id.to_string(),
                        data,
                    }))
                    .is_err()
                {
                    return; // client disconnected mid-stream
                }
            }
            Err(e) => {
                let _ = ptx.send(to_line(&ServerMsg::FileComplete {
                    transfer_id: transfer_id.to_string(),
                    ok: false,
                    path: String::new(),
                    error: Some(format!("read failed: {}", e)),
                }));
                return;
            }
        }
    }

    let _ = ptx.send(to_line(&ServerMsg::FileComplete {
        transfer_id: transfer_id.to_string(),
        ok: true,
        path: path.to_string(),
        error: None,
    }));
}

/// Raw TCP passthrough: client ⇄ upstream VNC server. Zero parsing.
async fn handle_vnc_client(mut client: TcpStream, upstream: String) {
    client.set_nodelay(true).ok();
    let peer = client
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "?".to_string());

    let mut up = match TcpStream::connect(&upstream).await {
        Ok(s) => s,
        Err(e) => {
            error!("upstream VNC ({}) unreachable: {}", upstream, e);
            return;
        }
    };
    up.set_nodelay(true).ok();
    info!("vnc client {} ⇄ {}", peer, upstream);

    match tokio::io::copy_bidirectional_with_sizes(&mut client, &mut up, PROXY_BUF, PROXY_BUF)
        .await
    {
        Ok((c2u, u2c)) => info!(
            "vnc client {} closed ({} B up, {} B down)",
            peer, c2u, u2c
        ),
        Err(e) => info!("vnc client {} ended: {}", peer, e),
    }
}

struct Args {
    /// If set, proxy to this upstream VNC server instead of capturing locally.
    upstream: Option<String>,
    listen_vnc: String,
    listen_collab: String,
    data_dir: PathBuf,
    /// Capture frame-rate cap (capture mode only).
    fps: u32,
    /// `--fps` was given: it caps every step of the picture setting.
    fps_explicit: bool,
    /// `--quality` was given: tile JPEG quality stays there.
    quality_explicit: bool,
    /// `--video-preset`: the picture setting to start with.
    video_preset: Option<String>,
    /// Which display to capture (0-based index; capture mode only).
    monitor: usize,
    /// Rotate rotated-display capture counter-clockwise instead of clockwise.
    /// (Not used on macOS, where ScreenCaptureKit delivers rotated displays
    /// upright.)
    #[allow(dead_code)]
    rotate_ccw: bool,
    /// Don't inject input from clients (capture mode only).
    view_only: bool,
    /// Force Raw encoding instead of Tight (capture mode only; for debugging).
    raw: bool,
    /// JPEG quality (1–100) for rich rectangles (capture mode only).
    quality: u8,
    /// Disable JPEG entirely — fully lossless zlib (sharper text, slower video).
    lossless: bool,
    /// H.264/WebCodecs video listen address (feature `video`).
    #[allow(dead_code)]
    video_listen: String,
    /// Video encode frame-rate cap (feature `video`). On macOS video frames are
    /// capture frames, so `--fps` governs both.
    #[allow(dead_code)]
    video_fps: u32,
    /// Video bitrate in kbit/s; 0 picks one from the resolution and frame rate.
    #[allow(dead_code)]
    video_kbps: u32,
    /// Disable the H.264 video stream even when built with feature `video`.
    #[allow(dead_code)]
    no_video: bool,
    /// Share this computer's sound on its own WebSocket (off unless asked).
    audio: bool,
    /// `--audio` was given (so say so where sound can't be shared).
    audio_explicit: bool,
    /// The audio stream's listen address.
    audio_listen: String,
    /// Mix the sound down to one channel: half the bandwidth.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    audio_mono: bool,
    /// HTTP port serving the browser web client.
    web_port: u16,
    /// WebSocket port for the web client's pixel/input stream.
    web_ws_port: u16,
    /// Disable the browser web client entirely.
    no_web: bool,
    /// Don't announce on the local network (mDNS).
    no_mdns: bool,
    /// Disable file transfer (clients can otherwise read/write host paths).
    no_file_transfer: bool,
    /// Run the hardware video pipeline self-test and exit (macOS, Windows).
    hw_selftest: bool,
    /// Windows: capture with `scrap` on the CPU instead of the GPU pipeline.
    #[allow(dead_code)]
    cpu_capture: bool,
    /// The browser client's theme for viewers who haven't picked one.
    theme: String,
    /// Let logged-in viewers run commands and open terminals on this computer
    /// (needs a password), and MCP agents run commands.
    allow_commands: bool,
    /// Serve the MCP endpoint for AI agents at http://<host>:<web-port>/mcp.
    mcp: bool,
    /// Append a JSON line per MCP tool call to this file.
    mcp_trace: Option<PathBuf>,
    /// Mouse or keyboard use this recent counts as "in use" (0: off).
    in_use_minutes: u64,
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        upstream: None,
        listen_vnc: "0.0.0.0:5900".to_string(),
        // Clients auto-discover the hub at VNC port + 1, so default to 5901.
        listen_collab: "0.0.0.0:5901".to_string(),
        data_dir: PathBuf::from("./collabvnc-data"),
        fps: 60,
        fps_explicit: false,
        quality_explicit: false,
        video_preset: None,
        monitor: capture::UNIFIED, // default: entire virtual desktop
        rotate_ccw: false,
        view_only: false,
        raw: false,
        quality: 80,
        lossless: false,
        video_listen: "0.0.0.0:5902".to_string(),
        video_fps: 30,
        video_kbps: 0,
        no_video: false,
        audio: true,
        audio_explicit: false,
        audio_listen: "0.0.0.0:5903".to_string(),
        audio_mono: false,
        web_port: 8080,
        web_ws_port: 8081,
        no_web: false,
        no_mdns: false,
        no_file_transfer: false,
        hw_selftest: false,
        cpu_capture: false,
        theme: collabvnc_core::theme::DEFAULT.to_string(),
        allow_commands: false,
        mcp: false,
        mcp_trace: None,
        in_use_minutes: 5,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--upstream" => args.upstream = Some(it.next().context("--upstream needs a value")?),
            "--listen" => args.listen_vnc = it.next().context("--listen needs a value")?,
            "--collab" => args.listen_collab = it.next().context("--collab needs a value")?,
            "--data-dir" => {
                args.data_dir = PathBuf::from(it.next().context("--data-dir needs a value")?)
            }
            "--fps" => {
                args.fps_explicit = true;
                args.fps = it
                    .next()
                    .context("--fps needs a value")?
                    .parse()
                    .context("--fps must be a number")?
            }
            "--monitor" => {
                let v = it.next().context("--monitor needs a value")?;
                args.monitor = if v.eq_ignore_ascii_case("all") || v.eq_ignore_ascii_case("desktop") {
                    capture::UNIFIED
                } else {
                    v.parse().context("--monitor must be a number or 'all'")?
                };
            }
            "--rotate-ccw" => args.rotate_ccw = true,
            "--view-only" => args.view_only = true,
            "--raw" => args.raw = true,
            "--lossless" => args.lossless = true,
            "--video-listen" => {
                args.video_listen = it.next().context("--video-listen needs a value")?
            }
            "--video-fps" => {
                args.video_fps = it
                    .next()
                    .context("--video-fps needs a value")?
                    .parse()
                    .context("--video-fps must be a number")?
            }
            "--video-kbps" => {
                args.video_kbps = it
                    .next()
                    .context("--video-kbps needs a value")?
                    .parse()
                    .context("--video-kbps must be a number")?
            }
            "--no-video" => args.no_video = true,
            "--video-preset" => {
                let v = it.next().context("--video-preset needs a value")?;
                if video::preset_index(&v).is_none() {
                    anyhow::bail!(
                        "--video-preset: {} isn't one of {}",
                        v,
                        video::PRESETS.iter().map(|p| p.id).collect::<Vec<_>>().join(", ")
                    );
                }
                args.video_preset = Some(v);
            }
            "--audio" => {
                args.audio = true;
                args.audio_explicit = true;
            }
            "--no-audio" => args.audio = false,
            "--audio-listen" => {
                args.audio_listen = it.next().context("--audio-listen needs a value")?
            }
            "--audio-mono" => args.audio_mono = true,
            "--web-port" => {
                args.web_port = it
                    .next()
                    .context("--web-port needs a value")?
                    .parse()
                    .context("--web-port must be a number")?
            }
            "--web-ws-port" => {
                args.web_ws_port = it
                    .next()
                    .context("--web-ws-port needs a value")?
                    .parse()
                    .context("--web-ws-port must be a number")?
            }
            "--no-web" => args.no_web = true,
            "--no-mdns" => args.no_mdns = true,
            "--theme" => args.theme = it.next().context("--theme needs a value")?.to_lowercase(),
            "--no-file-transfer" => args.no_file_transfer = true,
            // From the CollabVNC Server icon (collabvnc-tray): stop when it
            // goes, however it goes, so nothing's left holding the ports.
            "--exit-with-parent" => exit_with_parent(),
            "--allow-commands" => args.allow_commands = true,
            "--mcp" => args.mcp = true,
            "--mcp-trace" => args.mcp_trace = Some(PathBuf::from(it.next().context("--mcp-trace needs a file")?)),
            "--in-use-minutes" => {
                args.in_use_minutes = it
                    .next()
                    .context("--in-use-minutes needs a value")?
                    .parse()
                    .context("--in-use-minutes must be a whole number of minutes")?
            }
            "--mcp-token" | "--mcp-new-token" => {
                // Handled in main(), before anything starts.
            }
            "--set-password" | "--clear-password" | "--password-status" | "--no-standard-vnc" => {
                // Handled in main(), before anything starts.
            }
            "--hw-selftest" => args.hw_selftest = true,
            "--version" | "-V" => {
                println!("collabvnc-server {}", collabvnc_core::version::label());
                std::process::exit(0);
            }
            "--cpu-capture" => args.cpu_capture = true,
            "--quality" => {
                args.quality_explicit = true;
                args.quality = it
                    .next()
                    .context("--quality needs a value")?
                    .parse::<u8>()
                    .ok()
                    .filter(|q| (1..=100).contains(q))
                    .context("--quality must be 1–100")?
            }
            "--help" | "-h" => {
                println!(
                    "collabvnc-server {} — self-contained VNC server + collaboration hub\n\n\
                     By default it captures this machine's screen and serves it directly.\n\
                     Pass --upstream to instead proxy an existing VNC server.\n\n\
                     Options:\n\
                     \x20 --listen <addr>     VNC listen address        (default 0.0.0.0:5900)\n\
                     \x20 --collab <addr>     collab hub listen address (default 0.0.0.0:5901)\n\
                     \x20 --data-dir <path>   where chat/notes persist  (default ./collabvnc-data)\n\
                     \x20 --fps <n>           capture frame-rate cap     (default 60; self-limits to what the CPU can encode)\n\
                     \x20 --monitor <n|all>   display to capture, 0-based, or 'all' for the entire desktop (default all)\n\
                     \x20 --rotate-ccw        flip 90/270 rotation direction if an auto-rotated display comes out the wrong way\n\
                     \x20 --view-only         ignore client input (no remote control)\n\
                     \x20 --quality <1-100>   JPEG quality for video-grade speed (default 80)\n\
                     \x20 --lossless          disable JPEG; fully lossless (sharp text, slower)\n\
                     \x20 --raw               use Raw encoding instead of Tight (debug)\n\
                     \x20 --video-listen <a>  H.264 video stream address (default 0.0.0.0:5902; always on\n\
                     \x20                     macOS and Windows, elsewhere build with --features video)\n\
                     \x20 --video-fps <n>     video encode frame-rate cap (default 30; macOS uses --fps)\n\
                     \x20 --video-kbps <n>    video bitrate in kbit/s (default 0 = auto from size and rate)\n\
                     \x20 --no-video          disable the H.264 video stream\n\
                     \x20 --video-preset <p>  picture setting to start with: sharpest (15 fps), sharp (30),\n\
                     \x20                     balanced (60, default), smooth (60, lighter), fastest (up to 120).\n\
                     \x20                     Viewers can change it while it runs; the last choice is kept\n\
                     \x20 --no-audio          don't offer this computer's sound. By default it's offered on its\n\
                     \x20                     own port (Windows, macOS 13+), captured only while a viewer listens;\n\
                     \x20                     each viewer turns it on with the speaker button\n\
                     \x20 --audio-listen <a>  audio stream address (default 0.0.0.0:5903)\n\
                     \x20 --audio-mono        send the sound as one channel (half the bandwidth)\n\
                     \x20 --web-port <n>      browser web client HTTP port (default 8080)\n\
                     \x20 --web-ws-port <n>   web client WebSocket port    (default 8081)\n\
                     \x20 --no-web            disable the browser web client\n\
                     \x20 --no-mdns           don't announce this server on the local network (the apps\n\
                     \x20                     list announced servers under Add)\n\
                     \x20 --theme <id>        browser client theme for viewers who haven't picked one\n\
                     \x20                     (default graphite; add your own as <data-dir>/themes/<id>.toml)\n\
                     \x20 --no-file-transfer  disable file transfer (clients can otherwise read/write host paths)\n\
                     \x20 --allow-commands    let logged-in viewers run commands and open terminals here\n\
                     \x20                     (they need a password), and MCP agents too (the same). Every\n\
                     \x20                     command is logged to <data-dir>/audit.log\n\
                     \x20 --mcp               serve MCP for AI agents at http://<host>:<web-port>/mcp: commands,\n\
                     \x20                     files, chat, screenshots, mouse and keyboard. Viewers (logged in,\n\
                     \x20                     with a password) can also switch it in Settings; that's remembered in\n\
                     \x20                     <data-dir>/mcp-enabled.txt and wins over this. Needs the\n\
                     \x20                     server's password if it has one (Authorization: Bearer <password>)\n\
                     \x20 --mcp-trace <file>  with --mcp: append a JSON line per tool call to <file> (the\n\
                     \x20                     tool, its arguments, how long it took, what came back)\n\
                     \x20 --in-use-minutes <n> tell viewers who used the mouse or keyboard in the last n\n\
                     \x20                     minutes when they join, and when someone starts (default 5;\n\
                     \x20                     0 = off). Clients, the CLI and MCP agents can ask too\n\
                     \n\
                     Password (off unless set; asked once per connection, never per frame):\n\
                     \x20 --set-password      set it and exit: from COLLABVNC_PASSWORD, or typed in\n\
                     \x20   --no-standard-vnc   with --set-password: turn away standard VNC viewers, which\n\
                     \x20                     only check the first 8 characters (CollabVNC's clients use all)\n\
                     \x20 --clear-password    turn the password off and exit\n\
                     \x20 --password-status   say whether a password is set, and exit\n\
                     \n\
                     \x20 --hw-selftest       run the hardware capture + encode pipeline for a few seconds,\n\
                     \x20                     report what ran, and exit (0 = hardware works; macOS, Windows)\n\
                     \x20 --cpu-capture       Windows: capture on the CPU (scrap) instead of the GPU pipeline\n\
                     \x20 --upstream <addr>   proxy this VNC server instead of capturing\n\
                     \x20 --version, -V       print the version and exit",
                    collabvnc_core::version::label()
                );
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown flag: {} (try --help)", other),
        }
    }
    Ok(args)
}

/// `--service`, `--install-service <args>` and `--uninstall-service`: full
/// access on Windows (see `win::service`). Returns the exit code if one ran.
#[cfg(windows)]
fn service_command() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(String::as_str)?;
    let result = match first {
        "--service" => win::service::run(),
        "--install-service" => win::service::install(&args[1..]),
        "--uninstall-service" => win::service::uninstall(),
        _ => return None,
    };
    Some(match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    })
}

/// `--exit-with-parent`: exit when standard input closes, which it does when
/// the program that started this one (the tray icon, holding the other end)
/// exits or is killed.
fn exit_with_parent() {
    std::thread::spawn(|| {
        use std::io::Read;
        let mut buf = [0u8; 64];
        let mut stdin = std::io::stdin();
        while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
        info!("the CollabVNC Server icon closed: stopping");
        std::process::exit(0);
    });
}

/// `--set-password`, `--clear-password` and `--password-status`: do that and
/// say so. Returns true if one ran (the server then exits).
fn password_command(data_dir: &std::path::Path) -> Result<bool> {
    let flags: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| flags.iter().any(|a| a == f);
    if has("--set-password") {
        let pw = security::read_new_password()?;
        let path = security::set_password(data_dir, &pw, !has("--no-standard-vnc"))?;
        println!("Password set ({}). Restart the server for it to take effect.", path.display());
        if !has("--no-standard-vnc") && pw.chars().count() > 8 {
            println!("Standard VNC viewers check only its first 8 characters; CollabVNC's clients check all of it.");
        }
        return Ok(true);
    }
    if has("--clear-password") {
        if security::clear_password(data_dir)? {
            println!("Password removed. Restart the server for it to take effect.");
        } else {
            println!("No password was set.");
        }
        return Ok(true);
    }
    if has("--mcp-token") || has("--mcp-new-token") {
        // Gone: say what replaced it, for scripts and habits from before.
        eprintln!(
            "MCP has no token any more: on a server without a password it needs nothing, and on one \
             with a password agents send that (Authorization: Bearer <password>)."
        );
        return Ok(true);
    }
    if has("--password-status") {
        match security::load_login(data_dir)? {
            Some(_) => println!("A password is set ({}).", data_dir.join("login.json").display()),
            None => println!("No password is set: anyone who can reach this computer can connect."),
        }
        return Ok(true);
    }
    Ok(false)
}

/// Declare the process per-monitor DPI-aware (V2) so every Windows coordinate
/// API reports PHYSICAL pixels. `scrap`/DXGI always captures physical pixels and
/// the DEVMODE display positions are physical, so without this an unaware
/// process gets SCALED `SM_*SCREEN`/`SM_*VIRTUALSCREEN` metrics — making injected
/// pointer coordinates (enigo + the virtual-desktop SendInput normalization)
/// land off-target on any display whose scaling isn't 100%. Must run before any
/// window/metrics call. Falls back silently on older Windows.
#[cfg(windows)]
fn set_dpi_aware() {
    use windows_sys::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

#[cfg(not(windows))]
fn set_dpi_aware() {}

/// Bind the H.264 video WebSocket, if this build has an encoder to feed it.
#[cfg(any(feature = "video", target_os = "macos", windows))]
async fn start_video(args: &Args, security: &Arc<security::Security>) -> Option<video::VideoSink> {
    if args.no_video {
        return None;
    }
    // CPU capture on Windows has no hardware encoder behind it: only
    // OpenH264, if this build has it.
    if cfg!(all(windows, not(feature = "video"))) && args.cpu_capture {
        info!("H.264 video stream: off (--cpu-capture; build with --features video for OpenH264)");
        return None;
    }
    let encoder = if cfg!(target_os = "macos") {
        "VideoToolbox hardware encoder"
    } else if cfg!(windows) && !args.cpu_capture {
        "Media Foundation: the GPU's hardware encoder where it has one"
    } else {
        "OpenH264 software encoder"
    };
    match video::start_server(&args.video_listen, security.clone()).await {
        Ok(sink) => {
            info!("H.264 video stream: ws://{} ({})", args.video_listen, encoder);
            Some(sink)
        }
        Err(e) => {
            error!("video stream disabled: {:#}", e);
            None
        }
    }
}

/// Offer the computer's sound on its own WebSocket (unless `--no-audio`).
/// Viewers start with it off; it's captured only while one listens.
async fn start_audio(args: &Args, security: &Arc<security::Security>, hub: &Arc<Hub>) {
    if !args.audio {
        return;
    }
    if !cfg!(any(windows, target_os = "macos")) {
        if args.audio_explicit {
            warn!("--audio: sharing sound isn't available on this platform yet");
        }
        return;
    }
    // Everyone in the session hears about who is listening, and it's audited.
    let notice_hub = hub.clone();
    let notice: audio::ListenerNotice = Arc::new(move |ip: String, started: bool| {
        let what = if started { "started listening to this computer's sound" } else { "stopped listening" };
        notice_hub.security.audit("audio", &ip, what);
        notice_hub.broadcast(&ServerMsg::CommandNotice { user: format!("Someone at {}", ip), what: what.into() });
    });
    match audio::start_server(&args.audio_listen, security.clone(), notice).await {
        Ok(sink) => {
            let port = args.audio_listen.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()).unwrap_or(0);
            hub.audio_port.store(port as u32, Ordering::Relaxed);
            #[cfg(windows)]
            win::audio::spawn_capture(sink, args.audio_mono);
            #[cfg(target_os = "macos")]
            macos::audio::spawn_capture(sink, args.audio_mono);
            #[cfg(not(any(windows, target_os = "macos")))]
            let _ = sink;
            info!(
                "Audio stream: ws://{} (16-bit PCM, {}; captured only while someone listens; --no-audio turns it off)",
                args.audio_listen,
                if args.audio_mono { "mono" } else { "stereo" }
            );
            if !security.required() {
                warn!("Audio: anyone who can reach this computer can listen to it (set a password with --set-password)");
            }
        }
        Err(e) => error!("audio stream disabled: {:#}", e),
    }
}

/// No encoder in this build (not macOS or Windows, `video` feature off).
#[cfg(not(any(feature = "video", target_os = "macos", windows)))]
async fn start_video(_args: &Args, _security: &Arc<security::Security>) -> Option<video::VideoSink> {
    None
}

#[tokio::main]
async fn main() -> Result<()> {
    set_dpi_aware();
    #[cfg(windows)]
    if let Some(code) = service_command() {
        std::process::exit(code);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = parse_args()?;
    if password_command(&args.data_dir)? {
        return Ok(());
    }
    info!("CollabVNC server {}", collabvnc_core::version::label());
    if args.hw_selftest {
        #[cfg(target_os = "macos")]
        std::process::exit(macos::selftest::run(args.monitor, args.fps, args.video_kbps).await);
        #[cfg(windows)]
        std::process::exit(win::selftest::run(args.monitor, args.fps, args.video_kbps, !args.rotate_ccw).await);
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            eprintln!("--hw-selftest exercises the macOS and Windows hardware pipelines; it isn't available here.");
            std::process::exit(2);
        }
    }
    // Shared, switchable capture-display index (clients switch it live). Only
    // meaningful in capture mode; proxy mode advertises count 0 (no switching).
    let capture_mode = args.upstream.is_none();
    let monitor = Arc::new(AtomicUsize::new(args.monitor));
    let monitor_count = if capture_mode { capture::display_count() } else { 0 };
    // Virtual-desktop rectangle of the captured region, kept in sync by capture.
    // Input injection adds its origin so clicks land on the right monitor, and
    // clients read the whole rectangle to place their view on the desktop map.
    let mon_pos = if capture_mode {
        Some(Arc::new(MonitorPos::new()))
    } else {
        None
    };
    let security = Arc::new(security::Security::load(&args.data_dir, args.allow_commands)?);
    // The picture setting (frame rate against sharpness), kept between runs.
    let tuning = video::init_tuning(
        args.video_preset.as_deref().and_then(video::preset_index),
        args.fps_explicit.then_some(args.fps),
        Some(args.data_dir.join("video-preset.txt")),
        !args.quality_explicit && !args.lossless && !args.raw,
    );
    if args.upstream.is_none() {
        let p = &video::PRESETS[tuning.preset()];
        info!("Picture: {} (up to {} fps); viewers can change it", p.label, tuning.fps());
    }
    if security.required() {
        info!("Login: ON. Every viewer needs the password, once, when it connects");
    } else {
        warn!(
            "Login: off. Anyone who can reach this computer can view and control it \
             (set a password with --set-password)"
        );
    }
    if let Some(fp) = &security.fingerprint {
        info!("Collaboration channel encrypted (TLS). Identity: {}", fp);
    }
    if security.commands {
        warn!(
            "Commands: ON. {} can run programs here as this user; each is logged to {}",
            if security.required() {
                "Logged-in viewers and MCP agents"
            } else {
                "Nobody yet (set a password with --set-password)"
            },
            args.data_dir.join("audit.log").display()
        );
    }
    let hub = Arc::new(Hub::new(
        args.data_dir.join("collab.json"),
        !args.no_file_transfer,
        monitor.clone(),
        monitor_count,
        mon_pos.clone(),
        security.clone(),
        Arc::new(usage::Usage::new(args.in_use_minutes)),
        Arc::new(mcp::McpSwitch::load(&args.data_dir, args.mcp)),
    ));
    if hub.usage.enabled() {
        // Notice when use stops (or starts at the computer itself), every
        // two seconds; reports from clients are handled as they come.
        let hub = hub.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            loop {
                tick.tick().await;
                hub.in_use_changed();
            }
        });
    }
    {
        let store = hub.store.lock().unwrap();
        info!(
            "loaded collab store: {} notes, {} chat messages",
            store.notes.len(),
            store.chat.len()
        );
    }
    if args.no_file_transfer {
        info!("file transfer: DISABLED (--no-file-transfer)");
    } else if security.required() {
        info!("file transfer: on, for logged-in viewers (read and write any path this user can)");
    } else {
        warn!(
            "file transfer: ENABLED — connected clients can read and write ANY \
             path the server user can access, and the hub is unauthenticated. \
             Only run this on trusted networks (LAN/VPN); use --no-file-transfer to disable."
        );
    }

    // --- VNC: either capture this screen, or proxy an upstream server ---
    let vnc_listener = TcpListener::bind(&args.listen_vnc)
        .await
        .with_context(|| format!("cannot bind VNC listener on {}", args.listen_vnc))?;

    // Listed in the apps' Add form, unless it only listens on this computer.
    let listen_port = |a: &str, d: u16| a.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(d);
    if !args.no_mdns && !args.listen_vnc.starts_with("127.") && !args.listen_vnc.starts_with("localhost") {
        announce::start(
            listen_port(&args.listen_vnc, 5900),
            listen_port(&args.listen_collab, 5901),
            security.fingerprint.as_deref(),
            security.required(),
        );
    }

    if let Some(upstream) = args.upstream.clone() {
        // Proxy mode: zero-parse passthrough to a real VNC server.
        info!("VNC proxy:  {} → {}", args.listen_vnc, upstream);
        tokio::spawn(async move {
            loop {
                match vnc_listener.accept().await {
                    Ok((client, _)) => {
                        let upstream = upstream.clone();
                        tokio::spawn(handle_vnc_client(client, upstream));
                    }
                    Err(e) => {
                        error!("vnc accept error: {}", e);
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                }
            }
        });
    } else {
        // Capture mode: host this machine's screen directly.
        let (w, h) = capture::primary_dims(args.monitor).context("screen capture init failed")?;
        let surface = Arc::new(Mutex::new(Surface::new(w, h)));
        let (frame_tx, frame_rx) = watch::channel(0u64);
        // `monitor` / `monitor_count` / `mon_pos` are created above and shared
        // with the hub (so collab clients can switch displays and see the
        // desktop layout); reuse them here.
        let mon_pos = mon_pos.expect("capture mode always has a MonitorPos");

        // Start the video server before capture: on macOS and Windows the
        // capture thread feeds the hardware encoder directly, so it needs the
        // sink up front.
        let video_sink = start_video(&args, &security).await;

        // The audio stream: its own socket and capture thread, sharing
        // nothing with the screen or the video above.
        start_audio(&args, &security, &hub).await;

        // Windows: the GPU pipeline, falling back to `scrap` on the CPU when
        // it can't start. `gpu_video` says whether it's feeding the video.
        #[cfg(windows)]
        let gpu_video = !args.cpu_capture && {
            let started = win::spawn_capture(
                surface.clone(),
                frame_tx.clone(),
                args.fps,
                monitor.clone(),
                !args.rotate_ccw,
                mon_pos.clone(),
                video_sink.clone(),
                args.video_kbps,
            );
            if let Err(e) = &started {
                warn!(
                    "GPU capture unavailable ({e:#}); capturing on the CPU instead{}",
                    if cfg!(feature = "video") {
                        ", with OpenH264 for video"
                    } else {
                        ", without H.264 video (clients use tiles)"
                    }
                );
            }
            started.is_ok()
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let gpu_video = false;

        #[cfg(not(target_os = "macos"))]
        if !gpu_video {
            capture::spawn_capture(
                surface.clone(),
                frame_tx,
                args.fps,
                monitor.clone(),
                !args.rotate_ccw,
                mon_pos.clone(),
            );
        }
        #[cfg(target_os = "macos")]
        capture::spawn_capture(
            surface.clone(),
            frame_tx,
            args.fps,
            monitor.clone(),
            mon_pos.clone(),
            video_sink.clone(),
            args.video_kbps,
        );

        // Shared OS clipboard bridge (host ↔ clients).
        let (clip_bridge, clip_rx) = collabvnc_clip::Engine::start(&args.data_dir.join("clipboard"), true);
        // What's done with it, for viewers to see; never what was copied.
        clip_bridge.history.keep(collabvnc_clip::Keep { history: false, log: true });
        let _ = hub.clip.set(ClipHost { engine: clip_bridge.clone(), view_only: args.view_only });

        let input: Arc<dyn InputSink> = if args.view_only {
            Arc::new(NullInput)
        } else {
            #[cfg(target_os = "macos")]
            macos::warn_if_input_blocked();
            Arc::new(input::EnigoInput::spawn(clip_bridge.clone(), mon_pos.clone()))
        };

        // Raw forces raw; --lossless disables JPEG; otherwise JPEG at --quality.
        let jpeg_quality = if args.raw || args.lossless {
            None
        } else {
            Some(args.quality)
        };
        let encoding = if args.raw {
            "raw".to_string()
        } else if let Some(q) = jpeg_quality {
            format!("JPEG q{}", q)
        } else {
            "lossless".to_string()
        };
        info!(
            "VNC server: hosting {}x{} screen on {} ({}, {} encoding)",
            w,
            h,
            args.listen_vnc,
            if args.view_only { "view-only" } else { "interactive" },
            encoding,
        );

        // Software H.264 (OpenH264) reads the Surface. macOS doesn't need this:
        // its capture thread already feeds the hardware encoder.
        #[cfg(all(feature = "video", not(target_os = "macos")))]
        if let Some(sink) = video_sink.clone().filter(|_| !gpu_video) {
            video_sw::spawn(surface.clone(), sink, args.video_fps);
        }
        #[cfg(not(any(feature = "video", target_os = "macos")))]
        let _ = (video_sink, gpu_video);

        let opts = ServeOpts {
            raw: args.raw,
            jpeg_quality,
        };

        // Browser web client: serve the page + stream pixels/input over WS.
        if !args.no_web {
            let http_addr = format!("0.0.0.0:{}", args.web_port);
            let ws_addr = format!("0.0.0.0:{}", args.web_ws_port);
            // Bridge browser /collab sockets to the hub over loopback.
            let collab_port = args
                .listen_collab
                .rsplit(':')
                .next()
                .unwrap_or("5901")
                .to_string();
            let collab_connect = format!("127.0.0.1:{}", collab_port);
            let themes = web::WebThemes::load(&args.data_dir.join("themes"), &args.theme);
            // The endpoint is always there with the web port; whether it
            // answers is hub.mcp, switched live from a client's Settings.
            let mcp = {
                // Earlier versions' token: MCP uses the server's password now.
                let _ = std::fs::remove_file(args.data_dir.join(mcp::OLD_TOKEN_FILE));
                let where_ = format!(
                    "http://<this-host>:{}/mcp ({})",
                    args.web_port,
                    if security.required() {
                        "with the server's password: Authorization: Bearer <password>"
                    } else {
                        "no password needed"
                    }
                );
                let how = if hub.mcp.remembered() { "as last switched in Settings" } else if args.mcp { "--mcp" } else { "default" };
                if hub.mcp.is_on() {
                    info!("MCP for AI agents: on ({}): {}", how, where_);
                } else {
                    info!("MCP for AI agents: off ({}); a viewer can turn it on in Settings → Modules", how);
                }
                hub.mcp.available.store(true, Ordering::Relaxed);
                let m = mcp::Mcp::new(
                    hub.clone(),
                    security.clone(),
                    Some(mcp::ScreenParts {
                        surface: surface.clone(),
                        input: input.clone(),
                        view_only: args.view_only,
                        clipboard: clip_bridge.clone(),
                        mon_pos: mon_pos.clone(),
                    }),
                );
                if let Some(path) = &args.mcp_trace {
                    m.set_trace(path)?;
                    info!("MCP trace: {}", path.display());
                }
                Some(m)
            };
            match web::start_web(
                surface.clone(),
                frame_rx.clone(),
                input.clone(),
                clip_bridge.clone(),
                clip_rx.clone(),
                &http_addr,
                &ws_addr,
                args.web_ws_port,
                opts,
                collab_connect,
                monitor.clone(),
                monitor_count,
                mon_pos.clone(),
                themes,
                security.clone(),
                mcp,
                Arc::new(web::Pairing {
                    vnc_port: args.listen_vnc.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(5900),
                    collab_port: collab_port.parse().unwrap_or(5901),
                }),
            )
            .await
            {
                Ok(()) => info!(
                    "Web client: open http://<this-host>:{} in a browser (ws :{}; \
                     includes chat/notes/whiteboard/file-transfer via /collab)",
                    args.web_port, args.web_ws_port
                ),
                Err(e) => error!("web client disabled: {:#}", e),
            }
        }

        let gate = security.gate.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_vnc(
                vnc_listener,
                surface,
                frame_rx,
                input,
                clip_rx,
                "CollabVNC".to_string(),
                opts,
                gate,
            )
            .await
            {
                error!("vnc server stopped: {}", e);
            }
        });
    }

    // --- Collab hub ---
    let collab_listener = TcpListener::bind(&args.listen_collab)
        .await
        .with_context(|| format!("cannot bind collab listener on {}", args.listen_collab))?;
    info!("Collab hub: {}", args.listen_collab);
    info!("Point CollabVNC clients at the proxy port; the collab hub is discovered automatically.");

    loop {
        match collab_listener.accept().await {
            Ok((stream, peer)) => {
                let hub = hub.clone();
                tokio::spawn(async move {
                    if let Err(e) = accept_collab(stream, peer, hub).await {
                        warn!("collab client error: {}", e);
                    }
                });
            }
            Err(e) => {
                error!("collab accept error: {}", e);
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}
