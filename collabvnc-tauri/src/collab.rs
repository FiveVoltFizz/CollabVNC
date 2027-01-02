//! Client side of the CollabVNC collaboration channel.
//!
//! Connects to a collabvnc-server hub, keeps a local mirror of notes/chat/
//! presence that server pushes keep up to date, and forwards mutations.
//! Everything here lives on its own TCP socket — it never touches the
//! VNC frame path. The socket is encrypted (TLS) when the server has it, and
//! logs in when the server has a password (see `collab_conn`).

use base64::Engine;
use collabvnc_core::collab_conn::{self, CollabError, KnownHosts};
use collabvnc_core::collab_wire::{
    ClientMsg, CollabChatMsg, CollabNote, CollabStroke, FileEntry, InUser, MonitorRect, ServerMsg,
};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Hands a server push to the page (terminal output, command notices):
/// (event name, payload).
pub type Events = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

/// What the server offers, from its `Features` message.
#[derive(Clone, Copy, Default, Serialize)]
pub struct Features {
    pub login: bool,
    pub commands: bool,
    pub file_transfer: bool,
    /// The audio stream's port, when the server shares its sound.
    pub audio_port: Option<u16>,
    /// Whether AI agents can connect through the server's MCP endpoint;
    /// None when the server can't offer MCP.
    pub mcp: Option<bool>,
    /// This client may turn MCP on or off (it logged in with a password).
    pub mcp_switch: bool,
}

/// Client-side state of one in-progress file transfer.
#[derive(Clone, Default)]
pub struct Transfer {
    /// "download" (host → here) or "upload" (here → host).
    pub kind: String,
    pub name: String,
    pub total: u64,
    pub received: u64,
    pub done: bool,
    pub ok: bool,
    pub error: String,
    /// Host-side path (download source / upload destination, once known).
    pub host_path: String,
    /// Local path the download was written to (set by the command layer).
    pub saved_path: String,
    /// Download accumulation buffer; cleared once written to disk.
    pub buf: Vec<u8>,
    /// True once the command layer has flushed `buf` to `saved_path`.
    pub saved: bool,
    /// Where to save a download (the advanced file window's local folder);
    /// None: the Downloads folder.
    pub save_dir: Option<std::path::PathBuf>,
}

/// The host's display layout, mirrored from `ServerMsg::Monitors` and handed
/// to the UI so it can draw a map of the remote desktop.
#[derive(Clone, Default, Serialize)]
pub struct MonitorInfo {
    /// Number of physical displays; 0 = the host can't switch displays.
    pub count: u32,
    /// Selected display index, or 65535 for the entire virtual desktop.
    pub current: u32,
    /// Every display's rectangle on the virtual desktop. Empty if unknown.
    pub layout: Vec<MonitorRect>,
    /// The rectangle the framebuffer covers, if the host reported it.
    pub captured: Option<MonitorRect>,
    /// The host's OS ("macos", "windows", "linux"), if it reported one.
    pub host_os: Option<String>,
}

/// Result of a directory listing request.
#[derive(Clone, Default)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<FileEntry>,
    pub error: String,
    pub ready: bool,
}

pub struct CollabClient {
    pub notes: Arc<Mutex<Vec<CollabNote>>>,
    pub chat: Arc<Mutex<Vec<CollabChatMsg>>>,
    pub strokes: Arc<Mutex<Vec<CollabStroke>>>,
    pub users: Arc<Mutex<Vec<String>>>,
    /// AI agents working through the server's MCP endpoint right now.
    pub agents: Arc<Mutex<Vec<String>>>,
    pub connected: Arc<AtomicBool>,
    /// The host's display situation: how many displays it has, which one it is
    /// capturing, the shape of its virtual desktop, and which part of that the
    /// framebuffer covers. `count == 0` = the host can't switch displays
    /// (proxy mode / not a capture server).
    pub monitors: Arc<Mutex<MonitorInfo>>,
    /// transfer_id → live transfer state (file uploads/downloads).
    pub transfers: Arc<Mutex<HashMap<String, Transfer>>>,
    /// req_id → directory listing result.
    pub listings: Arc<Mutex<HashMap<String, Listing>>>,
    /// What the server offers (None until it says; older servers don't).
    pub features: Arc<Mutex<Option<Features>>>,
    /// Admits this client to the server's video stream (empty without login).
    pub ticket: String,
    /// The channel is encrypted.
    pub tls: bool,
    /// Who else has used the host's mouse or keyboard recently (this client
    /// left out), and how recent counts, in seconds. None until the server
    /// says; older servers never do.
    pub in_use: Arc<Mutex<Option<InUse>>>,
    /// The host's picture setting as the server last described it
    /// (`presets`, `current`, `by`). None from servers without one.
    pub video: Arc<Mutex<Option<serde_json::Value>>>,
    /// When this client last told the server its person used the screen.
    last_activity: Mutex<Option<Instant>>,
    /// Copies pictures and files between this clipboard and the host's.
    #[cfg(desktop)]
    pub clip: Arc<collabvnc_clip::Peer>,
    tx: mpsc::UnboundedSender<ClientMsg>,
}

/// Who's using the host, for the page.
#[derive(Clone, Default, Serialize)]
pub struct InUse {
    pub users: Vec<InUser>,
    pub window_secs: u64,
}

/// How often, at most, a client reports that its person is using the screen.
const ACTIVITY_EVERY: Duration = Duration::from_secs(5);

/// The Advanced clipboard module: pictures and files both ways, and the host's
/// log, or none of it. The host has its own say.
#[cfg(desktop)]
pub fn clip_policy(on: bool) -> collabvnc_clip::Policy {
    collabvnc_clip::Policy { send_pictures: on, send_files: on, take_pictures: on, take_files: on, want_log: on, show_log: false }
}

impl CollabClient {
    /// Connect to a collab hub and complete the handshake: TLS when the server
    /// has it, the login when it asks (with `password`), then the first Sync.
    /// Fails fast if the endpoint isn't a collab server (e.g. it's another VNC
    /// display).
    pub async fn connect(
        host: &str,
        port: u16,
        name: &str,
        password: Option<&str>,
        known: &KnownHosts,
        events: Events,
        #[cfg(desktop)] engine: Arc<collabvnc_clip::Engine>,
        #[cfg(desktop)] clip_on: bool,
        #[cfg(desktop)] label: &str,
    ) -> Result<Self, CollabError> {
        let addr = format!("{}:{}", host, port);
        let conn = collab_conn::connect(host, port, password, known).await?;
        let collab_conn::Connection { mut lines, mut writer, sync, tls, ticket, .. } = conn;

        let (init_notes, init_chat, init_users, init_strokes, init_agents) = match sync {
            ServerMsg::Sync { notes, chat, users, strokes, agents } => (notes, chat, users, strokes, agents),
            _ => return Err(CollabError::NotHub),
        };

        info!(
            "collab hub connected ({}{}): {} notes, {} chat messages, {} strokes",
            addr,
            if tls { ", encrypted" } else { "" },
            init_notes.len(),
            init_chat.len(),
            init_strokes.len()
        );

        let notes = Arc::new(Mutex::new(init_notes));
        let chat = Arc::new(Mutex::new(init_chat));
        let strokes = Arc::new(Mutex::new(init_strokes));
        let users = Arc::new(Mutex::new(init_users));
        let agents = Arc::new(Mutex::new(init_agents));
        let connected = Arc::new(AtomicBool::new(true));
        let monitors = Arc::new(Mutex::new(MonitorInfo::default()));
        let transfers: Arc<Mutex<HashMap<String, Transfer>>> = Arc::new(Mutex::new(HashMap::new()));
        let listings: Arc<Mutex<HashMap<String, Listing>>> = Arc::new(Mutex::new(HashMap::new()));
        let features: Arc<Mutex<Option<Features>>> = Arc::new(Mutex::new(None));
        let in_use: Arc<Mutex<Option<InUse>>> = Arc::new(Mutex::new(None));
        let video: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));

        // Writer task: serialize outgoing messages.
        let (tx, mut rx) = mpsc::unbounded_channel::<ClientMsg>();
        let conn_w = connected.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let mut line = match serde_json::to_string(&msg) {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                line.push('\n');
                if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                    break;
                }
            }
            conn_w.store(false, Ordering::Relaxed);
        });

        #[cfg(desktop)]
        let clip = {
            let (tx, events) = (tx.clone(), events.clone());
            collabvnc_clip::Peer::new(
                engine,
                label,
                clip_policy(clip_on),
                false,
                Box::new(move |msg| {
                    let _ = tx.send(ClientMsg::Clip { msg });
                }),
                Box::new(move |e| events("clipboard-copy", serde_json::to_value(&e).unwrap_or_default())),
            )
        };
        #[cfg(desktop)]
        let clip_r = clip.clone();

        // Reader task: apply server pushes to the mirrors.
        let notes_r = notes.clone();
        let chat_r = chat.clone();
        let strokes_r = strokes.clone();
        let users_r = users.clone();
        let agents_r = agents.clone();
        let conn_r = connected.clone();
        let monitors_r = monitors.clone();
        let transfers_r = transfers.clone();
        let listings_r = listings.clone();
        let features_r = features.clone();
        let in_use_r = in_use.clone();
        let video_r = video.clone();
        // This connection's id, to leave ourselves out of "who's using it".
        let mut my_id: Option<u64> = None;
        let b64 = base64::engine::general_purpose::STANDARD;
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let msg = match serde_json::from_str::<ServerMsg>(&line) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                match msg {
                    ServerMsg::Sync { notes, chat, users, strokes, agents } => {
                        *notes_r.lock().unwrap() = notes;
                        *chat_r.lock().unwrap() = chat;
                        *strokes_r.lock().unwrap() = strokes;
                        *users_r.lock().unwrap() = users;
                        *agents_r.lock().unwrap() = agents;
                    }
                    ServerMsg::Chat { msg } => {
                        let mut chat = chat_r.lock().unwrap();
                        if !chat.iter().any(|m| m.id == msg.id) {
                            chat.push(msg);
                        }
                    }
                    ServerMsg::Note { note } => {
                        let mut notes = notes_r.lock().unwrap();
                        if let Some(existing) =
                            notes.iter_mut().find(|n| n.id == note.id)
                        {
                            *existing = note;
                        } else {
                            notes.push(note);
                        }
                    }
                    ServerMsg::NoteDeleted { id } => {
                        notes_r.lock().unwrap().retain(|n| n.id != id);
                    }
                    ServerMsg::Stroke { stroke } => {
                        let mut strokes = strokes_r.lock().unwrap();
                        if !strokes.iter().any(|s| s.id == stroke.id) {
                            strokes.push(stroke);
                        }
                    }
                    ServerMsg::StrokesCleared => {
                        strokes_r.lock().unwrap().clear();
                    }
                    ServerMsg::Presence { users, agents } => {
                        *users_r.lock().unwrap() = users;
                        *agents_r.lock().unwrap() = agents;
                    }
                    ServerMsg::Monitors { count, current, layout, captured, host_os } => {
                        *monitors_r.lock().unwrap() =
                            MonitorInfo { count, current, layout, captured, host_os };
                    }

                    // ---- File transfer ----
                    ServerMsg::FileListResp { req_id, path, entries, error } => {
                        listings_r.lock().unwrap().insert(
                            req_id,
                            Listing {
                                path,
                                entries,
                                error: error.unwrap_or_default(),
                                ready: true,
                            },
                        );
                    }
                    ServerMsg::FileInfo { transfer_id, name, size } => {
                        let mut t = transfers_r.lock().unwrap();
                        let e = t.entry(transfer_id).or_default();
                        e.kind = "download".to_string();
                        e.name = name;
                        e.total = size;
                    }
                    ServerMsg::FileChunk { transfer_id, data } => {
                        if let Ok(bytes) = b64.decode(data.as_bytes()) {
                            let mut t = transfers_r.lock().unwrap();
                            if let Some(e) = t.get_mut(&transfer_id) {
                                e.received += bytes.len() as u64;
                                e.buf.extend_from_slice(&bytes);
                            }
                        }
                    }
                    ServerMsg::FileComplete { transfer_id, ok, path, error } => {
                        let mut t = transfers_r.lock().unwrap();
                        let e = t.entry(transfer_id).or_default();
                        e.done = true;
                        e.ok = ok;
                        e.host_path = path;
                        if let Some(err) = error {
                            e.error = err;
                        }
                    }

                    ServerMsg::Features { login, commands, file_transfer, client_id, audio_port, mcp, mcp_switch, .. } => {
                        *features_r.lock().unwrap() =
                            Some(Features { login, commands, file_transfer, audio_port, mcp, mcp_switch });
                        my_id = client_id;
                    }
                    // MCP was switched on or off (by someone, maybe us).
                    ServerMsg::McpState { on, by } => {
                        if let Some(f) = features_r.lock().unwrap().as_mut() {
                            f.mcp = Some(on);
                        }
                        events("mcp-state", serde_json::json!({ "on": on, "by": by }));
                    }
                    ServerMsg::InUse { users, window_secs } => {
                        let others = InUse {
                            users: users.into_iter().filter(|u| u.client_id.is_none() || u.client_id != my_id).collect(),
                            window_secs,
                        };
                        *in_use_r.lock().unwrap() = Some(others.clone());
                        events("in-use", serde_json::to_value(&others).unwrap_or_default());
                    }
                    // ---- Terminals and commands: straight to the page ----
                    ServerMsg::TermOutput { term_id, data } => {
                        events("term-output", serde_json::json!({ "term_id": term_id, "data": data }));
                    }
                    ServerMsg::TermExit { term_id, code, error } => {
                        events("term-exit", serde_json::json!({ "term_id": term_id, "code": code, "error": error }));
                    }
                    // The host's picture setting: kept, and handed to the
                    // page so every open slider follows a change.
                    ServerMsg::VideoSettings { presets, current, by } => {
                        let v = serde_json::json!({ "presets": presets, "current": current, "by": by });
                        *video_r.lock().unwrap() = Some(v.clone());
                        events("video-settings", v);
                    }
                    ServerMsg::CommandNotice { user, what } => {
                        events("command-notice", serde_json::json!({ "user": user, "what": what }));
                    }
                    // Where an AI agent is working: drawn over the screen.
                    ServerMsg::AgentPointer { agent, x, y, action, rect } => {
                        events(
                            "agent-pointer",
                            serde_json::json!({ "agent": agent, "x": x, "y": y, "action": action, "rect": rect }),
                        );
                    }
                    ServerMsg::Clip { msg } => {
                        #[cfg(desktop)]
                        clip_r.handle(msg);
                        #[cfg(mobile)]
                        let _ = msg; // never said Hello, so never sent any
                    }
                    // One-off commands are the CLI's; the login is over by now.
                    ServerMsg::ExecOutput { .. }
                    | ServerMsg::ExecExit { .. }
                    | ServerMsg::AuthRequired { .. }
                    | ServerMsg::AuthOk { .. }
                    | ServerMsg::AuthFailed { .. } => {}
                }
            }
            warn!("collab hub connection closed");
            conn_r.store(false, Ordering::Relaxed);
            #[cfg(desktop)]
            clip_r.cancel();
        });

        // Introduce ourselves for presence.
        let _ = tx.send(ClientMsg::Hello {
            name: name.to_string(),
        });
        // And say we can copy pictures and files; an older server ignores it.
        #[cfg(desktop)]
        clip.hello();

        Ok(Self {
            notes,
            chat,
            strokes,
            users,
            agents,
            connected,
            monitors,
            transfers,
            listings,
            features,
            ticket,
            tls,
            in_use,
            video,
            last_activity: Mutex::new(None),
            #[cfg(desktop)]
            clip,
            tx,
        })
    }

    /// This client's person is using the host's mouse or keyboard: tell the
    /// server, at most every few seconds.
    pub fn activity(&self) {
        let mut last = self.last_activity.lock().unwrap();
        if last.map_or(true, |t| t.elapsed() >= ACTIVITY_EVERY) {
            *last = Some(Instant::now());
            let _ = self.tx.send(ClientMsg::Activity);
        }
    }

    /// What the server offers. An older server, which doesn't say, offers
    /// files but no commands.
    pub fn features(&self) -> Features {
        self.features
            .lock()
            .unwrap()
            .unwrap_or(Features { file_transfer: true, ..Features::default() })
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn send(&self, msg: ClientMsg) {
        let _ = self.tx.send(msg);
    }
}
