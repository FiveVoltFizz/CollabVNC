use crate::clipboard::ClipboardBridge;
use crate::collab::{CollabClient, Events, MonitorInfo};
use collabvnc_core::collab_conn::{CollabError, KnownHosts};
use tauri::Emitter;
use base64::Engine;
use collabvnc_core::collab_wire::{
    ClientMsg, CollabChatMsg as ChatMsg, CollabNote as Note, CollabStroke as Stroke, FileEntry,
};
use collabvnc_vnc::{InputEvent, SharedFramebuffer, TileQueue};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use tauri::State;

// ---- Live VNC sessions (multiple can run concurrently) ----

pub struct SessionHandle {
    pub client: collabvnc_vnc::VncClient,
    pub fb: Arc<SharedFramebuffer>,
    pub input_tx: tokio::sync::mpsc::UnboundedSender<InputEvent>,
    pub host: String,
    pub port: u16,
    /// Connected collab hub (collabvnc-server), if one was discovered.
    pub collab: Option<Arc<CollabClient>>,
    /// Compressed-tile queue for browser-side decode (CollabVNC servers only).
    pub tiles: Option<Arc<TileQueue>>,
    /// Pauses the tiles while the page isn't reading them (see `set_tiles_paused`).
    pub tiles_paused: Option<tokio::sync::watch::Sender<bool>>,
}

pub struct AppState {
    /// sid → live session. Also read synchronously by the `frame://`
    /// protocol handler, hence std Mutex (hold briefly, never across await).
    pub sessions: Arc<std::sync::Mutex<HashMap<u32, SessionHandle>>>,
    pub next_sid: AtomicU32,
    /// App data root (workspaces.json + collab/ live here).
    pub data_dir: Arc<std::sync::Mutex<Option<PathBuf>>>,
    /// Local OS clipboard bridge (shared by all sessions).
    pub clipboard: Arc<ClipboardBridge>,
    /// Fires when the local clipboard changes (→ ClientCutText per session).
    pub clip_rx: tokio::sync::watch::Receiver<String>,
    /// The Advanced clipboard module is on: pictures and files, and a history.
    pub clip_media: std::sync::atomic::AtomicBool,
}

impl AppState {
    pub fn new(data_dir: Option<PathBuf>) -> Self {
        let (clipboard, clip_rx) =
            ClipboardBridge::start(&data_dir.clone().unwrap_or_else(|| std::env::temp_dir().join("CollabVNC")));
        Self {
            sessions: Arc::new(std::sync::Mutex::new(HashMap::new())),
            next_sid: AtomicU32::new(1),
            data_dir: Arc::new(std::sync::Mutex::new(data_dir)),
            clipboard,
            clip_rx,
            clip_media: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// Framebuffer for a session (used by the frame protocol handler).
    pub fn framebuffer(&self, sid: u32) -> Option<Arc<SharedFramebuffer>> {
        self.sessions.lock().unwrap().get(&sid).map(|h| h.fb.clone())
    }

    /// Tile queue for a session, if browser-side decode is active.
    pub fn tiles(&self, sid: u32) -> Option<Arc<TileQueue>> {
        self.sessions
            .lock()
            .unwrap()
            .get(&sid)
            .and_then(|h| h.tiles.clone())
    }
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Live collab hub connection for a session, if any.
fn collab_of(state: &AppState, sid: u32) -> Option<Arc<CollabClient>> {
    let sessions = state.sessions.lock().unwrap();
    sessions
        .get(&sid)
        .and_then(|h| h.collab.clone())
        .filter(|c| c.is_connected())
}

#[derive(Clone, Serialize)]
pub struct ConnectResult {
    pub sid: u32,
    pub width: u16,
    pub height: u16,
    /// True when a collab hub was found — notes/chat are shared & server-side.
    pub collab: bool,
    /// True when browser-side tile decode is active (CollabVNC server only).
    pub browser_decode: bool,
    /// Why the collab hub couldn't be used, when there is one but it refused
    /// (None for a plain VNC server, which simply has none). `collab_error_kind`:
    /// "identity" (its TLS identity changed), "password", "login", "other".
    pub collab_error: Option<String>,
    pub collab_error_kind: Option<String>,
    /// The collab hub's port (to forget its identity).
    pub hub_port: u16,
    /// The collaboration channel is encrypted.
    pub encrypted: bool,
    /// Terminals on the host are allowed for this session.
    pub commands: bool,
    /// Admits the page's video socket (empty without a server password).
    pub ticket: String,
    /// The server's audio stream port, when it shares its sound. The page
    /// opens that socket itself, like the video one, with the same ticket.
    pub audio_port: Option<u16>,
    /// The host allows file transfer (it can be started without).
    pub file_transfer: bool,
}

#[derive(Clone, Serialize)]
pub struct SessionStatus {
    pub sid: u32,
    pub host: String,
    pub port: u16,
    pub width: u16,
    pub height: u16,
    pub frame_number: u64,
    pub running: bool,
}

#[derive(Clone, Serialize)]
pub struct CollabStatus {
    pub remote: bool,
    pub users: Vec<String>,
    /// AI agents working through the server's MCP endpoint right now.
    pub agents: Vec<String>,
}

/// The app's version label, e.g. "Alpha 0.0.1".
#[tauri::command]
pub fn app_version() -> String {
    collabvnc_core::version::label()
}

/// The signed-in account's name (Windows, macOS, Linux), the collaboration
/// name until one is typed in. If it can't be read, this computer's name,
/// its first label only (macOS adds ".local", some networks a domain).
#[tauri::command]
pub fn account_name() -> String {
    let account = ["USERNAME", "USER", "LOGNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|n| n.trim().to_string())
        // A domain account can read DOMAIN\name: keep the name.
        .map(|n| n.rsplit('\\').next().unwrap_or_default().to_string())
        .find(|n| !n.is_empty() && n != "root" && !n.ends_with('$'));
    if let Some(name) = account {
        return name;
    }
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    host.split('.').next().unwrap_or_default().trim().to_string()
}

/// The colour themes: the built-in ones plus `<app data>/themes/*.toml`, and
/// a line for each theme file that couldn't be loaded.
#[tauri::command]
pub fn list_themes(state: State<'_, AppState>) -> collabvnc_core::theme::Themes {
    let dir = data_root(&state).ok().map(|d| d.join("themes"));
    collabvnc_core::theme::load(dir.as_deref())
}

/// Open the user's themes folder in the file manager, creating it (with a
/// sample theme to copy) the first time.
#[tauri::command]
pub fn open_themes_dir(state: State<'_, AppState>) -> Result<(), String> {
    let dir = data_root(&state)?.join("themes");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let sample = dir.join("example.toml.txt");
    if !sample.exists() {
        let _ = std::fs::write(&sample, collabvnc_core::theme::example());
    }
    let opener = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(&dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{opener}: {e}"))
}

/// The server identities this app has seen (TLS, trusted on first use).
fn known_hosts(state: &AppState) -> KnownHosts {
    KnownHosts::new(data_root(state).ok().map(|d| d.join("known_hosts.json")))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn connect_vnc(
    host: String,
    port: u16,
    display: Option<String>,
    password: Option<String>,
    collab_port: Option<u16>,
    name: Option<String>,
    browser_decode: Option<bool>,
    label: Option<String>,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<ConnectResult, String> {
    let config = collabvnc_vnc::vnc_client::VncClientConfig {
        host: host.clone(),
        port,
        display: display.unwrap_or_else(|| ":0".to_string()),
        username: None,
        password: password.clone(),
        frame_rate: 60,
    };

    let mut client = collabvnc_vnc::VncClient::new(config);
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();

    let (width, height) = tokio::time::timeout(
        tokio::time::Duration::from_secs(15),
        client.connect(),
    )
    .await
    .map_err(|_| format!("VNC connect timeout ({}:{})", host, port))?
    .map_err(|e| format!("VNC connect failed: {}", e))?;

    client.set_input_channel(input_rx);

    // Browser-side decode: only for our own server (whose Tight subset the JS
    // decoder understands). General TightVNC servers keep the in-Rust decode.
    let tiles = if browser_decode.unwrap_or(false) && client.server_name().as_deref() == Some("CollabVNC") {
        let q = Arc::new(TileQueue::new(Vec::new()));
        client.set_tile_queue(q.clone());
        Some(q)
    } else {
        None
    };
    // Pausing stops asking the host for pictures (none are sent meanwhile),
    // and resuming brings a whole one. For tiles nobody reads, and for every
    // session while the phone app is in the background.
    let (pause_tx, pause_rx) = tokio::sync::watch::channel(false);
    client.set_pause_channel(pause_rx);
    let tiles_paused = Some(pause_tx);
    let has_browser_decode = tiles.is_some();

    // What the clipboard history calls this host.
    let label = label.filter(|l| !l.trim().is_empty()).unwrap_or_else(|| host.clone());

    // Clipboard sync (both directions) with the local OS clipboard.
    // Remote → local: ServerCutText drains into the bridge.
    let (clip_in_tx, mut clip_in_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    client.set_clipboard_sink(clip_in_tx);
    {
        let cb = state.clipboard.clone();
        let label = label.clone();
        tokio::spawn(async move {
            while let Some(text) = clip_in_rx.recv().await {
                cb.set(text, &label);
            }
        });
    }
    // Local → remote: local clipboard changes become ClientCutText.
    {
        let mut clip_rx = state.clip_rx.clone();
        let itx = input_tx.clone();
        tokio::spawn(async move {
            while clip_rx.changed().await.is_ok() {
                let text = clip_rx.borrow().clone();
                if !text.is_empty() && itx.send(InputEvent::CutText(text)).is_err() {
                    break;
                }
            }
        });
    }

    let fb = client
        .start()
        .await
        .map_err(|e| format!("VNC frame loop failed: {}", e))?;

    // Discover the collab hub (collabvnc-server). Default: VNC port + 1.
    // Non-fatal — plain VNC servers simply don't have one.
    let hub_port = collab_port.unwrap_or(port.saturating_add(1));
    let user = name.unwrap_or_else(|| "Guest".to_string());
    let sid = state.next_sid.fetch_add(1, Ordering::Relaxed);
    // Terminal output and command notices go to the page as events.
    let events: Events = {
        let app = app.clone();
        Arc::new(move |name: &str, mut payload: serde_json::Value| {
            payload["sid"] = serde_json::json!(sid);
            let _ = app.emit(name, payload);
        })
    };
    let known = known_hosts(&state);
    let (collab, collab_error, collab_error_kind) =
        match CollabClient::connect(
            &host,
            hub_port,
            &user,
            password.as_deref(),
            &known,
            events,
            #[cfg(desktop)]
            state.clipboard.engine.clone(),
            #[cfg(desktop)]
            state.clip_media.load(Ordering::Relaxed),
            #[cfg(desktop)]
            &label,
        )
        .await
        {
            Ok(c) => (Some(Arc::new(c)), None, None),
            Err(CollabError::NotHub) => {
                tracing::info!("no collab hub at {}:{}", host, hub_port);
                (None, None, None)
            }
            Err(e) => {
                let kind = match &e {
                    CollabError::IdentityChanged { .. } | CollabError::TlsMissing { .. } => "identity",
                    CollabError::PasswordRequired => "password",
                    CollabError::LoginFailed(_) | CollabError::Unencrypted => "login",
                    // Nothing listening there: a plain VNC server.
                    CollabError::Other(_) => {
                        tracing::info!("no collab hub at {}:{} ({})", host, hub_port, e);
                        "none"
                    }
                    CollabError::NotHub => "none",
                };
                if kind == "none" {
                    (None, None, None)
                } else {
                    tracing::warn!("collab hub at {}:{}: {}", host, hub_port, e);
                    (None, Some(e.to_string()), Some(kind.to_string()))
                }
            }
        };
    let has_collab = collab.is_some();
    // The server says what it offers right after the handshake.
    if let Some(c) = &collab {
        for _ in 0..30 {
            if c.features.lock().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    let encrypted = collab.as_ref().is_some_and(|c| c.tls);
    let commands = collab.as_ref().is_some_and(|c| c.features().commands);
    let ticket = collab.as_ref().map(|c| c.ticket.clone()).unwrap_or_default();
    let audio_port = collab.as_ref().and_then(|c| c.features().audio_port);
    let file_transfer = collab.as_ref().is_some_and(|c| c.features().file_transfer);

    state.sessions.lock().unwrap().insert(
        sid,
        SessionHandle {
            client,
            fb,
            input_tx,
            host,
            port,
            collab,
            tiles,
            tiles_paused,
        },
    );

    Ok(ConnectResult {
        sid,
        width,
        height,
        collab: has_collab,
        browser_decode: has_browser_decode,
        collab_error,
        collab_error_kind,
        hub_port,
        encrypted,
        commands,
        ticket,
        audio_port,
        file_transfer,
    })
}

/// Which session the person is at (None: the grid, or another program). Only
/// that one trades pictures and files with this clipboard, so a copy doesn't
/// go to every host that happens to be connected.
#[tauri::command]
pub fn clip_here(sid: Option<u32>, state: State<'_, AppState>) {
    #[cfg(desktop)]
    for (id, c) in clip_sessions(&state) {
        c.clip.set_here(Some(id) == sid);
    }
    #[cfg(mobile)]
    let _ = (sid, state);
}

/// Turn the Advanced clipboard module on or off, for every session: copying
/// pictures and files, the history and the log. Off, nothing is kept.
#[tauri::command]
pub fn clip_media(on: bool, state: State<'_, AppState>) {
    state.clip_media.store(on, Ordering::Relaxed);
    #[cfg(desktop)]
    state.clipboard.engine.history.keep(collabvnc_clip::Keep { history: on, log: on });
    #[cfg(desktop)]
    for (_, c) in clip_sessions(&state) {
        if !on {
            c.clip.cancel();
        }
        c.clip.set_policy(crate::collab::clip_policy(on));
    }
}

/// Stop the copy a session is making.
#[tauri::command]
pub fn clip_stop(sid: u32, state: State<'_, AppState>) {
    #[cfg(desktop)]
    if let Some(c) = collab_of(&state, sid) {
        c.clip.cancel();
    }
    #[cfg(mobile)]
    let _ = (sid, state);
}

/// What the Clipboard panel shows: the history, and what was done with this
/// computer's clipboard and with the host's of session `sid`.
#[tauri::command]
pub async fn clip_history(sid: u32, state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    #[cfg(desktop)]
    {
        let history = state.clipboard.engine.history.clone();
        let host = collab_of(&state, sid).map(|c| c.clip.their_log()).unwrap_or_default();
        // It looks whether copied files are still there.
        tokio::task::spawn_blocking(move || {
            let b64 = base64::engine::general_purpose::STANDARD;
            let items: Vec<serde_json::Value> = history
                .items()
                .into_iter()
                .map(|i| {
                    let thumb = i.thumb.as_ref().map(|t| format!("data:image/png;base64,{}", b64.encode(t)));
                    let mut v = serde_json::to_value(&i).unwrap_or_default();
                    v["thumb"] = serde_json::json!(thumb);
                    v
                })
                .collect();
            serde_json::json!({ "items": items, "here": history.actions(), "host": host })
        })
        .await
        .map_err(|e| e.to_string())
    }
    #[cfg(mobile)]
    {
        let _ = (sid, state);
        Ok(serde_json::json!({ "items": [], "here": [], "host": [] }))
    }
}

/// Copy an item of the history again.
#[tauri::command]
pub async fn clip_again(id: u64, state: State<'_, AppState>) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let engine = state.clipboard.engine.clone();
        engine.copy_again(id).await
    }
    #[cfg(mobile)]
    {
        let _ = (id, state);
        Ok(())
    }
}

/// Take one item out of the history, or (no `id`) clear it and the log.
#[tauri::command]
pub fn clip_forget(id: Option<u64>, state: State<'_, AppState>) {
    #[cfg(desktop)]
    state.clipboard.engine.history.forget(id);
    #[cfg(mobile)]
    let _ = (id, state);
}

#[cfg(desktop)]
fn clip_sessions(state: &AppState) -> Vec<(u32, Arc<CollabClient>)> {
    state.sessions.lock().unwrap().iter().filter_map(|(id, h)| Some((*id, h.collab.clone()?))).collect()
}

/// Trust a server's TLS identity before the first connection: from a pairing
/// QR code, which the person at the server showed. `fingerprint` is the
/// SHA-256 in hex, with or without colons; `port` is the collab port.
/// `only_if_new` (a server found on the network, whose announcement anyone
/// there could fake): only when no identity is stored for it yet, which is
/// no weaker than trusting the first connection.
#[tauri::command]
pub fn pin_server_identity(
    host: String,
    port: u16,
    fingerprint: String,
    only_if_new: Option<bool>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let hex: String = fingerprint.chars().filter(|c| *c != ':').collect::<String>().to_uppercase();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("That pairing code's identity isn't valid".into());
    }
    let pretty = (0..64).step_by(2).map(|i| &hex[i..i + 2]).collect::<Vec<_>>().join(":");
    let known = known_hosts(&state);
    let key = format!("{}:{}", host, port);
    if only_if_new.unwrap_or(false) && known.get(&key).is_some() {
        return Ok(());
    }
    known.remember(&key, &pretty);
    Ok(())
}

/// A CollabVNC server announcing itself on the local network.
#[derive(serde::Serialize)]
pub struct FoundServer {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub collab_port: u16,
    pub fingerprint: String,
    pub password: bool,
}

/// CollabVNC servers on the local network (mDNS), listening for about a
/// second and a half.
#[tauri::command]
pub async fn discover_servers() -> Vec<FoundServer> {
    tokio::task::spawn_blocking(|| {
        let Ok(daemon) = mdns_sd::ServiceDaemon::new() else { return Vec::new() };
        let Ok(rx) = daemon.browse("_collabvnc._tcp.local.") else { return Vec::new() };
        let until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        let mut found: Vec<FoundServer> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
            let Ok(ev) = rx.recv_timeout(left) else { break };
            let mdns_sd::ServiceEvent::ServiceResolved(info) = ev else { continue };
            // The first answer can come before the address does: wait for it.
            let Some(ip) = info.get_addresses_v4().into_iter().find(|ip| !ip.is_loopback()) else { continue };
            if !seen.insert(info.get_fullname().to_string()) {
                continue;
            }
            let port = info.get_port();
            let name = mdns_sd::instance_name_unescaped(info.get_fullname());
            found.push(FoundServer {
                name: name.trim_end_matches("._collabvnc._tcp.local.").to_string(),
                host: ip.to_string(),
                port,
                collab_port: info.get_property_val_str("c").and_then(|c| c.parse().ok()).unwrap_or(port + 1),
                fingerprint: info.get_property_val_str("fp").unwrap_or("").to_string(),
                password: info.get_property_val_str("pw") == Some("1"),
            });
        }
        let _ = daemon.shutdown();
        found.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        found
    })
    .await
    .unwrap_or_default()
}

/// Forget a server's TLS identity, so the next connection trusts the one it
/// presents (after the server was reinstalled).
#[tauri::command]
pub fn forget_server_identity(host: String, port: u16, state: State<'_, AppState>) -> bool {
    known_hosts(&state).forget(&format!("{}:{}", host, port))
}

// ---- Terminals on the host (servers that allow commands) ----
// Output arrives as `term-output` events ({sid, term_id, data: base64}), the
// end as `term-exit` ({sid, term_id, code, error}).

fn collab_for_terminal(state: &AppState, sid: u32) -> Result<Arc<CollabClient>, String> {
    let c = collab_of(state, sid).ok_or("This session has no collaboration channel")?;
    if !c.features().commands {
        return Err("This server doesn't allow terminals".into());
    }
    Ok(c)
}

#[tauri::command]
pub fn term_open(sid: u32, term_id: String, cols: u16, rows: u16, state: State<'_, AppState>) -> Result<(), String> {
    collab_for_terminal(&state, sid)?.send(ClientMsg::TermOpen { term_id, cols, rows, shell: None });
    Ok(())
}

#[tauri::command]
pub fn term_input(sid: u32, term_id: String, data: String, state: State<'_, AppState>) -> Result<(), String> {
    collab_for_terminal(&state, sid)?.send(ClientMsg::TermInput { term_id, data });
    Ok(())
}

#[tauri::command]
pub fn term_resize(sid: u32, term_id: String, cols: u16, rows: u16, state: State<'_, AppState>) -> Result<(), String> {
    collab_for_terminal(&state, sid)?.send(ClientMsg::TermResize { term_id, cols, rows });
    Ok(())
}

#[tauri::command]
pub fn term_close(sid: u32, term_id: String, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(c) = collab_of(&state, sid) {
        c.send(ClientMsg::TermClose { term_id });
    }
    Ok(())
}

#[tauri::command]
pub async fn disconnect_vnc(sid: u32, state: State<'_, AppState>) -> Result<(), String> {
    let handle = state.sessions.lock().unwrap().remove(&sid);
    if let Some(mut handle) = handle {
        handle.client.disconnect().await;
        // CollabClient tasks end when their socket drops with the handle.
    }
    Ok(())
}

/// Status of all live sessions — lightweight, for the UI status poll.
#[tauri::command]
pub async fn poll_sessions(state: State<'_, AppState>) -> Result<Vec<SessionStatus>, String> {
    let sessions = state.sessions.lock().unwrap();
    Ok(sessions
        .iter()
        .map(|(&sid, h)| {
            let st = h.fb.state.lock().unwrap();
            SessionStatus {
                sid,
                host: h.host.clone(),
                port: h.port,
                width: st.width,
                height: st.height,
                frame_number: st.frame_number,
                running: h.client.is_running(),
            }
        })
        .collect())
}

#[tauri::command]
pub async fn collab_status(sid: u32, state: State<'_, AppState>) -> Result<CollabStatus, String> {
    match collab_of(&state, sid) {
        Some(c) => Ok(CollabStatus {
            remote: true,
            users: c.users.lock().unwrap().clone(),
            agents: c.agents.lock().unwrap().clone(),
        }),
        None => Ok(CollabStatus { remote: false, users: vec![], agents: vec![] }),
    }
}

/// Pause or resume a browser-decode session's tiles. The page pauses them
/// while it isn't reading them (the expanded session while H.264 drives the
/// view, sessions in other workspaces), since the queue would otherwise fill
/// and drop its oldest tiles, losing parts of the picture. Resuming asks the
/// server for a full frame. Does nothing for other sessions.
#[tauri::command]
pub async fn set_tiles_paused(sid: u32, paused: bool, state: State<'_, AppState>) -> Result<(), String> {
    let sessions = state.sessions.lock().unwrap();
    let h = sessions.get(&sid).ok_or("No such session")?;
    if let Some(tx) = &h.tiles_paused {
        tx.send_replace(paused);
    }
    Ok(())
}

// Input commands aren't async: Tauri runs each async call as a task of its
// own, so a click's press and release could reach the host out of order (a
// lost or stuck click). Sync ones run one by one, in the order sent, and are
// only a channel send.
#[tauri::command]
pub fn send_input(
    sid: u32,
    button_mask: u8,
    x: u16,
    y: u16,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let sessions = state.sessions.lock().unwrap();
    let h = sessions.get(&sid).ok_or("No such session")?;
    if let Some(c) = &h.collab {
        c.activity();
    }
    h.input_tx
        .send(InputEvent::Pointer { buttons: button_mask, x, y })
        .map_err(|_| "Input channel closed".to_string())
}

#[tauri::command]
pub fn send_key(
    sid: u32,
    down: bool,
    keysym: u32,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let sessions = state.sessions.lock().unwrap();
    let h = sessions.get(&sid).ok_or("No such session")?;
    if let Some(c) = &h.collab {
        c.activity();
    }
    h.input_tx
        .send(InputEvent::Key { down, keysym })
        .map_err(|_| "Input channel closed".to_string())
}

/// Who else has used the host's mouse or keyboard recently. Null until the
/// server has said (or when it never does: no hub, or an older server).
#[tauri::command]
pub fn who_is_using(sid: u32, state: State<'_, AppState>) -> Result<Option<crate::collab::InUse>, String> {
    let sessions = state.sessions.lock().unwrap();
    let h = sessions.get(&sid).ok_or("No such session")?;
    Ok(h.collab.as_ref().and_then(|c| c.in_use.lock().unwrap().clone()))
}

#[tauri::command]
pub fn ping() -> String {
    "pong".to_string()
}

// ---- Workspaces: saved connection groups, persisted to disk ----

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct ConnDef {
    pub id: String,
    pub label: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub display: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub collab_port: Option<u16>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub connections: Vec<ConnDef>,
}

fn data_root(state: &AppState) -> Result<PathBuf, String> {
    state
        .data_dir
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "Data dir not initialized".to_string())
}

#[tauri::command]
pub async fn list_workspaces(state: State<'_, AppState>) -> Result<Vec<Workspace>, String> {
    let path = data_root(&state)?.join("workspaces.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(_) => Ok(vec![]),
    }
}

#[tauri::command]
pub async fn save_workspaces(
    workspaces: Vec<Workspace>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let root = data_root(&state)?;
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(&workspaces).map_err(|e| e.to_string())?;
    std::fs::write(root.join("workspaces.json"), bytes).map_err(|e| e.to_string())
}

// ---- Collaboration: notes + chat ----
// Primary path: the session's collab hub (server-side state, shared by all
// clients, pushed live). Fallback: local JSON files keyed by host_port, so
// notes still work against plain VNC servers.

#[derive(Clone, Serialize, Deserialize, Default)]
struct LocalStore {
    notes: Vec<Note>,
    chat: Vec<ChatMsg>,
    #[serde(default)]
    strokes: Vec<Stroke>,
}

fn sanitize_key(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect()
}

fn local_path(state: &AppState, sid: u32) -> Result<PathBuf, String> {
    let sessions = state.sessions.lock().unwrap();
    let h = sessions.get(&sid).ok_or("No such session")?;
    let key = sanitize_key(&format!("{}_{}", h.host, h.port));
    Ok(data_root(state)?.join("collab").join(format!("{}.json", key)))
}

fn local_load(state: &AppState, sid: u32) -> Result<LocalStore, String> {
    let path = local_path(state, sid)?;
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(_) => Ok(LocalStore::default()),
    }
}

fn local_save(state: &AppState, sid: u32, store: &LocalStore) -> Result<(), String> {
    let path = local_path(state, sid)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(store).map_err(|e| e.to_string())?;
    std::fs::write(&path, bytes).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_notes(sid: u32, state: State<'_, AppState>) -> Result<Vec<Note>, String> {
    if let Some(c) = collab_of(&state, sid) {
        return Ok(c.notes.lock().unwrap().clone());
    }
    Ok(local_load(&state, sid)?.notes)
}

/// The host's display layout: how many displays it has, which one it captures,
/// where each sits on the virtual desktop, and the region the framebuffer
/// covers. `count == 0` = the host can't switch displays.
#[tauri::command]
pub async fn list_monitors(sid: u32, state: State<'_, AppState>) -> Result<MonitorInfo, String> {
    if let Some(c) = collab_of(&state, sid) {
        Ok(c.monitors.lock().unwrap().clone())
    } else {
        Ok(MonitorInfo::default())
    }
}

/// The host's picture setting (frame rate against sharpness): its steps and
/// the one in use, or null when the server has none.
#[tauri::command]
pub async fn video_settings(sid: u32, state: State<'_, AppState>) -> Result<Option<serde_json::Value>, String> {
    Ok(collab_of(&state, sid).and_then(|c| c.video.lock().unwrap().clone()))
}

/// Change the host's picture setting to step `index`. Like the display, it's
/// the host's: everyone's picture changes.
#[tauri::command]
pub async fn set_video_preset(sid: u32, index: u32, state: State<'_, AppState>) -> Result<(), String> {
    let c = collab_of(&state, sid).ok_or("This session has no collaboration channel")?;
    c.send(ClientMsg::SetVideoPreset { index });
    Ok(())
}

/// The host's MCP switch for AI agents: `mcp` is null when the server can't
/// offer MCP, `can_switch` whether this client may change it.
#[tauri::command]
pub async fn mcp_state(sid: u32, state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let f = collab_of(&state, sid).map(|c| c.features()).unwrap_or_default();
    Ok(serde_json::json!({ "mcp": f.mcp, "can_switch": f.mcp_switch }))
}

/// Turn the host's MCP endpoint on or off, for everyone. The server takes it
/// only from a client that logged in, and answers with `mcp-state`.
#[tauri::command]
pub async fn set_mcp(sid: u32, on: bool, state: State<'_, AppState>) -> Result<(), String> {
    let c = collab_of(&state, sid).ok_or("This session has no collaboration channel")?;
    if !c.features().mcp_switch {
        return Err("Only someone who logged in with the host's password can change this".into());
    }
    c.send(ClientMsg::SetMcp { on });
    Ok(())
}

/// Switch the host's captured display (65535 = entire desktop). Global switch.
#[tauri::command]
pub async fn select_monitor(sid: u32, index: u32, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(c) = collab_of(&state, sid) {
        c.send(ClientMsg::MonitorSelect { index });
    }
    Ok(())
}

#[tauri::command]
pub async fn save_note(
    sid: u32,
    mut note: Note,
    state: State<'_, AppState>,
) -> Result<Note, String> {
    let now = now_ts();
    note.updated_at = now;

    if let Some(c) = collab_of(&state, sid) {
        // Assign the id client-side so the server's broadcast is idempotent
        // with our optimistic mirror update.
        if note.id.is_empty() {
            note.id = uuid::Uuid::new_v4().to_string();
            note.created_at = now;
        }
        {
            let mut notes = c.notes.lock().unwrap();
            if let Some(existing) = notes.iter_mut().find(|n| n.id == note.id) {
                *existing = note.clone();
            } else {
                notes.push(note.clone());
            }
        }
        c.send(ClientMsg::NoteSave { note: note.clone() });
        return Ok(note);
    }

    // Local fallback
    let mut store = local_load(&state, sid)?;
    if note.id.is_empty() {
        note.id = uuid::Uuid::new_v4().to_string();
        note.created_at = now;
        store.notes.push(note.clone());
    } else if let Some(existing) = store.notes.iter_mut().find(|n| n.id == note.id) {
        note.created_at = existing.created_at;
        *existing = note.clone();
    } else {
        store.notes.push(note.clone());
    }
    local_save(&state, sid, &store)?;
    Ok(note)
}

#[tauri::command]
pub async fn delete_note(sid: u32, id: String, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(c) = collab_of(&state, sid) {
        c.notes.lock().unwrap().retain(|n| n.id != id);
        c.send(ClientMsg::NoteDelete { id });
        return Ok(());
    }
    let mut store = local_load(&state, sid)?;
    store.notes.retain(|n| n.id != id);
    local_save(&state, sid, &store)
}

#[tauri::command]
pub async fn list_chat(sid: u32, state: State<'_, AppState>) -> Result<Vec<ChatMsg>, String> {
    if let Some(c) = collab_of(&state, sid) {
        return Ok(c.chat.lock().unwrap().clone());
    }
    Ok(local_load(&state, sid)?.chat)
}

#[tauri::command]
pub async fn send_chat(
    sid: u32,
    author: String,
    text: String,
    state: State<'_, AppState>,
) -> Result<ChatMsg, String> {
    let msg = ChatMsg {
        id: uuid::Uuid::new_v4().to_string(),
        author,
        text,
        ts: now_ts(),
    };

    if let Some(c) = collab_of(&state, sid) {
        // Optimistic append; the server broadcast with the same id dedupes.
        c.chat.lock().unwrap().push(msg.clone());
        c.send(ClientMsg::Chat { msg: msg.clone() });
        return Ok(msg);
    }

    let mut store = local_load(&state, sid)?;
    store.chat.push(msg.clone());
    let len = store.chat.len();
    if len > 500 {
        store.chat.drain(0..len - 500);
    }
    local_save(&state, sid, &store)?;
    Ok(msg)
}

// ---- Collaboration: whiteboard strokes ----

#[tauri::command]
pub async fn list_strokes(sid: u32, state: State<'_, AppState>) -> Result<Vec<Stroke>, String> {
    if let Some(c) = collab_of(&state, sid) {
        return Ok(c.strokes.lock().unwrap().clone());
    }
    Ok(local_load(&state, sid)?.strokes)
}

#[tauri::command]
pub async fn add_stroke(
    sid: u32,
    mut stroke: Stroke,
    state: State<'_, AppState>,
) -> Result<Stroke, String> {
    if stroke.id.is_empty() {
        stroke.id = uuid::Uuid::new_v4().to_string();
    }
    stroke.created_at = now_ts();

    if let Some(c) = collab_of(&state, sid) {
        c.strokes.lock().unwrap().push(stroke.clone());
        c.send(ClientMsg::StrokeAdd { stroke: stroke.clone() });
        return Ok(stroke);
    }

    let mut store = local_load(&state, sid)?;
    store.strokes.push(stroke.clone());
    let len = store.strokes.len();
    if len > 4000 {
        store.strokes.drain(0..len - 4000);
    }
    local_save(&state, sid, &store)?;
    Ok(stroke)
}

#[tauri::command]
pub async fn clear_strokes(sid: u32, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(c) = collab_of(&state, sid) {
        c.strokes.lock().unwrap().clear();
        c.send(ClientMsg::StrokeClear);
        return Ok(());
    }
    let mut store = local_load(&state, sid)?;
    store.strokes.clear();
    local_save(&state, sid, &store)
}

// ---- File transfer (client ⇄ host filesystem, via the collab hub) ----
// Requires a CollabVNC server (the hub performs the host-side I/O). Plain VNC
// servers have no hub, so these commands error out.

/// Raw bytes per upload chunk; base64 inflates this ~33% on the wire.
const FT_CHUNK: usize = 64 * 1024;

#[derive(Clone, Serialize)]
pub struct RemoteListing {
    pub path: String,
    pub entries: Vec<FileEntry>,
    pub error: String,
}

#[derive(Clone, Serialize)]
pub struct TransferStatus {
    pub kind: String,
    pub name: String,
    pub total: u64,
    pub received: u64,
    pub done: bool,
    pub ok: bool,
    pub error: String,
    pub host_path: String,
    pub saved_path: String,
}

fn require_collab(state: &AppState, sid: u32) -> Result<Arc<CollabClient>, String> {
    collab_of(state, sid)
        .ok_or_else(|| "File transfer needs a CollabVNC server (no collab hub on this session)".to_string())
}

/// List a directory on the host. Empty `path` → the host's home directory.
#[tauri::command]
pub async fn ft_list_remote(
    sid: u32,
    path: String,
    state: State<'_, AppState>,
) -> Result<RemoteListing, String> {
    let c = require_collab(&state, sid)?;
    let req_id = uuid::Uuid::new_v4().to_string();
    c.send(ClientMsg::FileListReq { req_id: req_id.clone(), path: path.clone() });

    // The reader task fills `listings` asynchronously; poll briefly for it.
    for _ in 0..120 {
        if let Some(l) = c.listings.lock().unwrap().remove(&req_id) {
            return Ok(RemoteListing { path: l.path, entries: l.entries, error: l.error });
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err("timed out listing host directory".to_string())
}

/// A folder on this computer, for the advanced file window's left pane.
#[derive(Clone, Serialize)]
pub struct LocalListing {
    pub path: String,
    /// The folder above, or empty at the top (a root, or the drive list).
    pub parent: String,
    pub entries: Vec<FileEntry>,
    pub error: String,
}

/// List a folder on this computer. Empty `path` → the home folder. On
/// Windows, "<drives>" (the parent of a drive root) lists the drives.
#[tauri::command]
pub async fn ft_list_local(path: String) -> Result<LocalListing, String> {
    tokio::task::spawn_blocking(move || list_local(&path)).await.map_err(|e| e.to_string())
}

fn list_local(path: &str) -> LocalListing {
    #[cfg(windows)]
    if path == "<drives>" {
        let entries = (b'A'..=b'Z')
            .map(|c| format!("{}:\\", c as char))
            .filter(|d| Path::new(d).exists())
            .map(|d| FileEntry { name: d.clone(), path: d, is_dir: true, size: 0, modified: None })
            .collect();
        return LocalListing { path: String::new(), parent: String::new(), entries, error: String::new() };
    }
    // The starting folder: home on a computer; on a phone, where downloads
    // go (an app's home there is its own private folder).
    let dir = if path.is_empty() {
        PHONE_DOWNLOADS
            .get()
            .cloned()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"))
    } else {
        PathBuf::from(path)
    };
    let parent = match dir.parent() {
        Some(p) => p.to_string_lossy().to_string(),
        #[cfg(windows)]
        None => "<drives>".to_string(),
        #[cfg(not(windows))]
        None => String::new(),
    };
    let shown = dir.to_string_lossy().to_string();
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) => return LocalListing { path: shown, parent, entries: vec![], error: e.to_string() },
    };
    let mut entries: Vec<FileEntry> = rd
        .flatten()
        .map(|ent| {
            let meta = ent.metadata().ok();
            FileEntry {
                name: ent.file_name().to_string_lossy().to_string(),
                path: ent.path().to_string_lossy().to_string(),
                is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64),
            }
        })
        .collect();
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    LocalListing { path: shown, parent, entries, error: String::new() }
}

/// Upload a file on this computer, read here rather than passed through the
/// page, to the folder `dest_path` on the host.
#[tauri::command]
pub async fn ft_upload_local(
    sid: u32,
    local_path: String,
    dest_path: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let c = require_collab(&state, sid)?;
    let p = PathBuf::from(&local_path);
    if p.is_dir() {
        return Err("Folders can't be sent yet; send the files in it".into());
    }
    let name = p.file_name().map(|s| s.to_string_lossy().to_string()).ok_or("not a file")?;
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(&p))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("cannot read {}: {}", name, e))?;
    Ok(send_upload(&c, dest_path, name, bytes))
}

/// Begin downloading a host file to this machine, into `local_dir` (the
/// advanced file window's folder) or else the Downloads folder. Returns a
/// transfer id to poll.
#[tauri::command]
pub async fn ft_download(
    sid: u32,
    path: String,
    local_dir: Option<String>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let c = require_collab(&state, sid)?;
    let transfer_id = uuid::Uuid::new_v4().to_string();
    {
        let mut t = c.transfers.lock().unwrap();
        let e = t.entry(transfer_id.clone()).or_default();
        e.kind = "download".to_string();
        e.host_path = path.clone();
        e.save_dir = local_dir.filter(|d| !d.is_empty()).map(PathBuf::from);
        e.name = Path::new(&path)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "download".to_string());
    }
    c.send(ClientMsg::FileGet { transfer_id: transfer_id.clone(), path });
    Ok(transfer_id)
}

/// Upload bytes (base64 from the webview) to `dest_path` on the host.
#[tauri::command]
pub async fn ft_upload(
    sid: u32,
    dest_path: String,
    name: String,
    data_b64: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let c = require_collab(&state, sid)?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let bytes = b64.decode(data_b64.as_bytes()).map_err(|_| "bad file data".to_string())?;
    Ok(send_upload(&c, dest_path, name, bytes))
}

/// Send `bytes` to the host as `name` in the folder `dest_path`; returns the
/// transfer id.
fn send_upload(c: &CollabClient, dest_path: String, name: String, bytes: Vec<u8>) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    let size = bytes.len() as u64;
    let transfer_id = uuid::Uuid::new_v4().to_string();

    {
        let mut t = c.transfers.lock().unwrap();
        let e = t.entry(transfer_id.clone()).or_default();
        e.kind = "upload".to_string();
        e.name = name.clone();
        e.total = size;
    }

    c.send(ClientMsg::FileSendBegin {
        transfer_id: transfer_id.clone(),
        dest_path,
        name,
        size,
    });
    let mut sent = 0u64;
    for chunk in bytes.chunks(FT_CHUNK) {
        c.send(ClientMsg::FileSendChunk {
            transfer_id: transfer_id.clone(),
            data: b64.encode(chunk),
        });
        sent += chunk.len() as u64;
        if let Some(e) = c.transfers.lock().unwrap().get_mut(&transfer_id) {
            e.received = sent;
        }
    }
    c.send(ClientMsg::FileSendEnd { transfer_id: transfer_id.clone() });
    transfer_id
}

/// Poll a transfer. Completed downloads are flushed to the Downloads folder
/// here (on first observation of completion) and `saved_path` is filled in.
#[tauri::command]
pub async fn ft_status(
    sid: u32,
    transfer_id: String,
    state: State<'_, AppState>,
) -> Result<TransferStatus, String> {
    let c = require_collab(&state, sid)?;

    // Decide whether to flush a finished download while holding the lock only
    // long enough to copy the buffer out.
    let mut to_write: Option<(String, Vec<u8>, Option<PathBuf>)> = None;
    {
        let mut t = c.transfers.lock().unwrap();
        let e = t.get_mut(&transfer_id).ok_or("no such transfer")?;
        if e.kind == "download" && e.done && e.ok && !e.saved {
            to_write = Some((e.name.clone(), std::mem::take(&mut e.buf), e.save_dir.clone()));
        }
    }

    if let Some((name, bytes, save_dir)) = to_write {
        let dir = save_dir.unwrap_or_else(|| downloads_dir(&state));
        let safe = Path::new(&name)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "download".to_string());
        let target = unique_path(&dir, &safe);
        let _ = std::fs::create_dir_all(&dir);
        let mut t = c.transfers.lock().unwrap();
        let e = t.get_mut(&transfer_id).ok_or("no such transfer")?;
        match std::fs::write(&target, &bytes) {
            Ok(()) => {
                e.saved = true;
                e.saved_path = target.to_string_lossy().to_string();
            }
            Err(err) => {
                e.ok = false;
                e.error = format!("save failed: {}", err);
            }
        }
    }

    let t = c.transfers.lock().unwrap();
    let e = t.get(&transfer_id).ok_or("no such transfer")?;
    Ok(TransferStatus {
        kind: e.kind.clone(),
        name: e.name.clone(),
        total: e.total,
        received: e.received,
        done: e.done,
        ok: e.ok,
        error: e.error.clone(),
        host_path: e.host_path.clone(),
        saved_path: e.saved_path.clone(),
    })
}

/// Cancel an in-progress transfer.
#[tauri::command]
pub async fn ft_cancel(
    sid: u32,
    transfer_id: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if let Some(c) = collab_of(&state, sid) {
        c.send(ClientMsg::FileCancel { transfer_id: transfer_id.clone() });
        if let Some(e) = c.transfers.lock().unwrap().get_mut(&transfer_id) {
            e.done = true;
            e.ok = false;
            if e.error.is_empty() {
                e.error = "cancelled".to_string();
            }
        }
    }
    Ok(())
}

/// The phone's shared Download folder (Android), set as the app starts:
/// `dirs` knows nothing of Android's storage, Tauri's path resolver does.
pub static PHONE_DOWNLOADS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Where completed downloads are written: the OS Downloads folder, falling
/// back to the app data dir if that can't be resolved.
fn downloads_dir(state: &AppState) -> PathBuf {
    PHONE_DOWNLOADS
        .get()
        .cloned()
        .or_else(dirs::download_dir)
        .or_else(|| state.data_dir.lock().unwrap().clone())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Avoid clobbering: if `dir/name` exists, append " (1)", " (2)", …
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = p.extension().map(|s| s.to_string_lossy().to_string());
    for i in 1..10_000 {
        let fname = match &ext {
            Some(e) => format!("{} ({}).{}", stem, i, e),
            None => format!("{} ({})", stem, i),
        };
        let cand = dir.join(fname);
        if !cand.exists() {
            return cand;
        }
    }
    candidate
}
