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
//!
//! The channel can be encrypted: a client that opens with a TLS ClientHello
//! gets TLS (see `collab_conn`), and one that waits gets plain text, as older
//! clients do. A server with a password sends `AuthRequired` first instead of
//! Sync, and Sync follows a correct `Auth`. Older clients read AuthRequired as
//! "not a collab hub" and carry on without collaboration.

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
/// One step of the host's picture setting (frame rate against sharpness),
/// as the server describes it, from sharpest to fastest.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct VideoPresetInfo {
    pub id: String,
    pub label: String,
    /// The frame-rate cap at this step.
    pub fps: u32,
    pub hint: String,
}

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
    /// Last modified, seconds since 1970. Older servers leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
}

/// What kind of thing was copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipKind {
    Picture,
    Files,
}

/// One file or folder of a clipboard copy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipEntry {
    /// Relative, with `/` between folders. The receiver checks it: never
    /// trusted as a path.
    pub path: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dir: bool,
    #[serde(default)]
    pub size: u64,
    /// Milliseconds since 1970: as fine as every system keeps, so a copy has
    /// the same date as what it was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
    /// May be run as a program (macOS and Linux).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exec: bool,
}

/// Something done with a clipboard, for the people using it: no contents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClipAction {
    /// How long ago, in milliseconds (two computers' clocks may differ).
    pub ago_ms: u64,
    /// "copied" (at that computer), "received", "sent", "failed", "too_big"
    /// or "stopped".
    pub what: String,
    /// The other side; empty when it was done at that computer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub who: String,
    /// It was coming to that computer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incoming: bool,
    /// "text", "picture" or "files".
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default)]
    pub count: u32,
    /// Bytes; characters for text. 0: not known.
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Copying pictures and files through the clipboard (text goes with the
/// screen, as VNC's cut text). The same messages both ways. Nothing is sent
/// to a side that hasn't said Hello, so older versions never see any.
///
/// A copy is announced with its name and size only (Offer). The other side
/// asks for it (Want) and gets Manifest, then every file's bytes end to end
/// in that order as Data, then End. It answers with Ack as it goes, which is
/// what keeps the sender from flooding the channel, and Done once the copy is
/// on its clipboard.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClipMsg {
    /// What this side takes. Sent again when that changes.
    /// `log`: and wants to hear what's done with the other's clipboard.
    Hello {
        pictures: bool,
        files: bool,
        #[serde(default)]
        log: bool,
    },
    /// What was done with this side's clipboard: everything it remembers in
    /// answer to a Hello, then each new action. Oldest first.
    Log { items: Vec<ClipAction> },
    /// The text with this digest (SHA-256) came from a password manager or the
    /// like: it mustn't be kept in a history.
    Private { digest: String },
    Offer {
        id: String,
        kind: ClipKind,
        /// The first item's name.
        name: String,
        /// How many items were copied (a folder is one).
        count: u32,
        size: u64,
        /// Tells two copies of the same thing apart from a new one.
        digest: String,
        /// Why it can't be copied (too big, unreadable). Nothing to ask for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    Want { id: String },
    Manifest { id: String, entries: Vec<ClipEntry> },
    /// Base64.
    Data { id: String, data: String },
    End {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Ack { id: String, received: u64 },
    Done {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Either side: the offer is out of date, or the copy was stopped.
    Cancel { id: String },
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

    /// Change the host's picture setting to step `index` of the presets its
    /// `VideoSettings` listed. Like MonitorSelect, it's the host's: it changes
    /// the picture for every connected client.
    SetVideoPreset { index: u32 },
    /// Turn the host's MCP endpoint for AI agents on or off. Like the picture
    /// setting it's the host's, for everyone; the server takes it from anyone
    /// who got in (`Features::mcp_switch`) and remembers it.
    SetMcp { on: bool },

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

    // ---- Login (only when the server has a password) ----
    /// The answer to `AuthRequired`: hex `auth::proof(key, challenge)`.
    Auth { proof: String },
    /// From the server's own browser bridge, before `Auth`: the address of
    /// the browser it carries, so wrong guesses count against that browser
    /// and not against the bridge. Ignored unless it comes from the server's
    /// own computer.
    Via { peer: String },

    // ---- Commands on the host (only when the server allows them) ----
    /// Run one command on the host and stream its output back: ExecOutput*,
    /// then ExecExit. `shell` is "powershell" (the Windows default), "cmd",
    /// "sh" (the default elsewhere), "bash" or "zsh". Standard input is closed.
    ExecStart {
        req_id: String,
        command: String,
        #[serde(default)]
        shell: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        /// Kill it after this long. None: no limit.
        #[serde(default)]
        timeout_secs: Option<u64>,
    },
    /// Stop a running command.
    ExecCancel { req_id: String },
    /// Open an interactive terminal on the host (a real pseudo-terminal).
    TermOpen {
        term_id: String,
        cols: u16,
        rows: u16,
        #[serde(default)]
        shell: Option<String>,
    },
    /// Keystrokes for a terminal, as the terminal emulator produced them.
    TermInput { term_id: String, data: String },
    TermResize { term_id: String, cols: u16, rows: u16 },
    TermClose { term_id: String },

    // ---- Who's using the computer ----
    /// This client's person is using the shared screen's mouse or keyboard.
    /// Sent at most every few seconds while they are.
    Activity,
    /// Ask who has used the computer recently: the server replies `InUse`
    /// to this client.
    WhoIsUsing,

    /// Pictures and files on the clipboard.
    Clip { msg: ClipMsg },
}

/// Someone who has used the shared computer's mouse or keyboard recently.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InUser {
    /// Their name in the session; for `local`, the computer's account name.
    pub name: String,
    /// "viewer" (a CollabVNC client), "agent" (an AI agent over MCP), "local"
    /// (someone at the computer itself) or "vnc" (a viewer that doesn't say
    /// who it is).
    pub kind: String,
    /// The collaboration connection it came from (kind "viewer"), so a client
    /// can leave itself out: compare with `Features::client_id`.
    #[serde(default)]
    pub client_id: Option<u64>,
    /// Seconds since they last used it.
    pub idle_secs: u64,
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
        /// AI agents working through the server's MCP endpoint right now
        /// (a tool call in the last minute). Older servers leave it out.
        #[serde(default)]
        agents: Vec<String>,
    },
    Chat { msg: CollabChatMsg },
    Note { note: CollabNote },
    NoteDeleted { id: String },
    Stroke { stroke: CollabStroke },
    StrokesCleared,
    /// Who's connected: people's clients, and AI agents working right now.
    Presence {
        users: Vec<String>,
        #[serde(default)]
        agents: Vec<String>,
    },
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

    // ---- Login ----
    /// The server has a password: answer with `ClientMsg::Auth`. Hex fields.
    AuthRequired {
        salt: String,
        iterations: u32,
        challenge: String,
    },
    /// Logged in. `ticket` admits this client to the video stream, which
    /// has no challenge of its own.
    AuthOk {
        #[serde(default)]
        ticket: String,
    },
    /// Not logged in; the server closes the connection after this.
    AuthFailed { reason: String },

    /// What this server offers. Sent after Sync; older clients ignore it.
    Features {
        login: bool,
        tls: bool,
        commands: bool,
        file_transfer: bool,
        /// This connection's id, as `InUser::client_id` gives it.
        #[serde(default)]
        client_id: Option<u64>,
        /// How recent use counts as "in use", in seconds; 0: the server
        /// doesn't track it.
        #[serde(default)]
        in_use_secs: u64,
        /// The port of the audio stream (a WebSocket, see the server's
        /// `audio.rs`), when the server shares its sound. Older servers
        /// leave it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio_port: Option<u16>,
        /// Whether AI agents can connect through MCP right now. Absent when
        /// the server can't offer MCP (no web port, or an older server).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp: Option<bool>,
        /// Whether this client may turn MCP on or off (`SetMcp`): anyone who
        /// got in (with a password, people who logged in). False from servers
        /// before 0.0.8 that had no password.
        #[serde(default)]
        mcp_switch: bool,
    },

    /// MCP was turned on or off (`by` names who did it). Sent to everyone.
    McpState {
        on: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },

    /// The host's picture setting: the steps it offers, from sharpest to
    /// fastest, and the one in use. Sent after Features, and to everyone when
    /// someone changes it (`by` names them). Older servers don't send it, and
    /// clients then show no setting.
    VideoSettings {
        presets: Vec<VideoPresetInfo>,
        current: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },

    // ---- Commands (to the requesting client only) ----
    /// Output from a running command. `stream` is "stdout" or "stderr"; the
    /// bytes are decoded as UTF-8, invalid sequences replaced.
    ExecOutput {
        req_id: String,
        stream: String,
        data: String,
    },
    /// A command finished. `code` is its exit code (None if it was killed);
    /// `error` says why it didn't run or was stopped.
    ExecExit {
        req_id: String,
        #[serde(default)]
        code: Option<i32>,
        #[serde(default)]
        error: Option<String>,
    },
    /// Terminal output, base64: a chunk may end mid-character.
    TermOutput { term_id: String, data: String },
    TermExit {
        term_id: String,
        #[serde(default)]
        code: Option<i32>,
        #[serde(default)]
        error: Option<String>,
    },
    /// Broadcast to everyone: someone ran a command or opened a terminal on
    /// the host, so the people watching know.
    CommandNotice { user: String, what: String },

    /// Who has used the computer's mouse or keyboard within the last
    /// `window_secs`, most recent first. Broadcast whenever that changes,
    /// and sent to one client in answer to `WhoIsUsing`.
    InUse { users: Vec<InUser>, window_secs: u64 },

    /// Where an AI agent is working, so the people watching can see it: its
    /// pointer (framebuffer pixels) as it moves, presses or scrolls, or the
    /// control it works by name (`rect`: x, y, w, h). Sent only as an agent
    /// acts; clients that don't know it skip it.
    AgentPointer {
        agent: String,
        x: u16,
        y: u16,
        /// "move", "press", "release", "scroll" or "element".
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rect: Option<(u16, u16, u16, u16)>,
    },

    /// Pictures and files on the clipboard (to one client, once it has said
    /// `ClipMsg::Hello`).
    Clip { msg: ClipMsg },
}
