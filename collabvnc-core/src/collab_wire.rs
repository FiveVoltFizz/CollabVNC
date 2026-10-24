//! Wire protocol for the CollabVNC collaboration channel.
//!
//! Newline-delimited JSON over a dedicated TCP socket — deliberately kept
//! OFF the VNC framebuffer connection so collaboration traffic can never
//! add latency to the pixel path.
//!
//! Handshake: the server sends a `ServerMsg::Sync` line immediately on
//! accept. Clients use that as the protocol signature — if the first line
//! isn't a valid Sync, the endpoint is not a collab hub (it might be
//! another VNC display) and the client falls back to local storage.

use serde::{Deserialize, Serialize};

/// A sticky note pinned to framebuffer coordinates.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CollabNote {
    pub id: String,
    pub x: f32,
    pub y: f32,
    /// On-screen size in CSS pixels. 0 means "use the default size" so older
    /// stored notes (and clients) that never set a size keep working.
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
    pub color: String,
    pub text: String,
    pub author: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A chat message in the session room.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CollabChatMsg {
    pub id: String,
    pub author: String,
    pub text: String,
    pub ts: i64,
}

/// A freehand annotation stroke drawn over the shared screen. Points are
/// normalized to [0,1] of the framebuffer so they survive resolution changes.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CollabStroke {
    pub id: String,
    pub color: String,
    pub width: f32,
    pub points: Vec<[f32; 2]>,
    pub author: String,
    pub created_at: i64,
}

/// One display's rectangle on the host's virtual desktop, in desktop
/// coordinates (which may be negative — the primary display sits at 0,0).
/// Clients use these to draw the real shape of a multi-monitor arrangement.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// One entry in a host-directory listing (file-transfer browser).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Client → server messages.
///
/// File-transfer messages are point-to-point between a client and the host
/// (the collabvnc-server process). The host performs the filesystem I/O on
/// behalf of the requesting client and replies only to that client.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Introduce yourself (presence).
    Hello { name: String },
    /// Send a chat message. The server stamps `ts` and assigns `id` if empty.
    Chat { msg: CollabChatMsg },
    /// Create or update a note. The server assigns `id` if empty.
    NoteSave { note: CollabNote },
    NoteDelete { id: String },
    /// Add a whiteboard stroke. The server assigns `id` if empty.
    StrokeAdd { stroke: CollabStroke },
    /// Erase all whiteboard strokes.
    StrokeClear,
    /// Request a full state resync.
    Sync,

    /// Ask the host to capture a different display. `index` is the 0-based
    /// display, or 65535 (== capture::UNIFIED) for the entire virtual desktop.
    /// This is a GLOBAL switch — it changes the view for every connected client.
    MonitorSelect { index: u32 },

    // ---- File transfer (client ⇄ host filesystem) ----
    /// List a directory on the host. `path` empty → host home directory.
    FileListReq { req_id: String, path: String },
    /// Download a host file to this client. The host replies with FileInfo,
    /// a stream of FileChunk, then FileComplete.
    FileGet { transfer_id: String, path: String },
    /// Begin uploading a file to the host at `dest_path` (written verbatim).
    FileSendBegin {
        transfer_id: String,
        dest_path: String,
        name: String,
        size: u64,
    },
    /// One base64-encoded chunk of an in-progress upload, in order.
    FileSendChunk { transfer_id: String, data: String },
    /// Finish an upload; the host flushes the file and replies FileComplete.
    FileSendEnd { transfer_id: String },
    /// Abort an in-progress transfer in either direction.
    FileCancel { transfer_id: String },
}

/// Server → client messages (broadcast to every connected client).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Full state. Always the first message after connect.
    Sync {
        notes: Vec<CollabNote>,
        chat: Vec<CollabChatMsg>,
        users: Vec<String>,
        #[serde(default)]
        strokes: Vec<CollabStroke>,
    },
    Chat { msg: CollabChatMsg },
    Note { note: CollabNote },
    NoteDeleted { id: String },
    Stroke { stroke: CollabStroke },
    StrokesCleared,
    Presence { users: Vec<String> },
    /// Available capture displays and the current selection. `count` is the
    /// number of physical displays; `current` is the selected index (or 65535
    /// for the entire desktop). Sent on connect and whenever it changes.
    /// `count == 0` means the host can't switch displays (e.g. proxy mode).
    ///
    /// `layout` is every attached display's rectangle on the virtual desktop
    /// (empty when the host can't report geometry), and `captured` is the
    /// rectangle the framebuffer currently covers — together they let a client
    /// draw the desktop's true shape and locate its view within it. Both are
    /// optional so older hosts/clients keep interoperating.
    ///
    /// `host_os` is the host's `std::env::consts::OS` ("macos", "windows",
    /// "linux") when it captures its own screen, so a client can offer
    /// OS-specific controls such as switching macOS desktops (Spaces). Absent
    /// in proxy mode and from older hosts.
    Monitors {
        count: u32,
        current: u32,
        #[serde(default)]
        layout: Vec<MonitorRect>,
        #[serde(default)]
        captured: Option<MonitorRect>,
        #[serde(default)]
        host_os: Option<String>,
    },

    // ---- File transfer (host → requesting client only; NOT broadcast) ----
    /// Result of a FileListReq. `error` is set if the directory couldn't be read.
    FileListResp {
        req_id: String,
        path: String,
        entries: Vec<FileEntry>,
        #[serde(default)]
        error: Option<String>,
    },
    /// A download is starting: total size and the file's base name.
    FileInfo {
        transfer_id: String,
        name: String,
        size: u64,
    },
    /// One base64-encoded chunk of a download, in order.
    FileChunk { transfer_id: String, data: String },
    /// Terminal status for a transfer in either direction. For uploads, `path`
    /// is the absolute path the host wrote. `ok=false` carries `error`.
    FileComplete {
        transfer_id: String,
        ok: bool,
        #[serde(default)]
        path: String,
        #[serde(default)]
        error: Option<String>,
    },
}
