//! The host's sound, fetched by the app rather than by the page.
//!
//! The page plays the server's audio stream (`--audio`, its own WebSocket
//! port), but a WebSocket opened by the page itself doesn't get out of the
//! Mac app's WebKit view to a remote host, while the app's own connections
//! do. So the app opens the stream here and hands the page each message as an
//! `audio-bridge` event: `{id, kind: "open" | "text" | "bin" | "error" |
//! "close", data?}`, binary packets in base64 (50 small packets a second).
//! The page wraps this in a WebSocket look-alike (`BridgeSocket` in app.js),
//! so the player is the same one the browser client uses.

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::Manager;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// What the page asks of an open stream.
enum Cmd {
    Send(String),
    Close,
}

fn bridges() -> &'static Mutex<HashMap<u32, mpsc::UnboundedSender<Cmd>>> {
    static B: OnceLock<Mutex<HashMap<u32, mpsc::UnboundedSender<Cmd>>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// How long to wait for the server before telling the page there's none.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);

/// Open the audio stream at `url` (ws:// only). Returns the id that tags its
/// events; the page should listen for `audio-bridge` before calling this.
#[tauri::command]
pub async fn audio_open(app: tauri::AppHandle, url: String) -> Result<u32, String> {
    if !url.starts_with("ws://") {
        return Err("only ws:// audio streams are supported".into());
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    bridges().lock().unwrap().insert(id, tx);
    let emit = move |kind: &str, data: Option<String>| {
        let _ = app.emit_all("audio-bridge", serde_json::json!({ "id": id, "kind": kind, "data": data }));
    };
    tokio::spawn(async move {
        let ws = match tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(url.as_str())).await {
            Ok(Ok((ws, _))) => ws,
            Ok(Err(e)) => {
                tracing::info!("audio stream {}: {}", url, e);
                emit("error", Some(e.to_string()));
                bridges().lock().unwrap().remove(&id);
                return;
            }
            Err(_) => {
                tracing::info!("audio stream {}: timed out", url);
                emit("error", Some("timed out".into()));
                bridges().lock().unwrap().remove(&id);
                return;
            }
        };
        tracing::info!("audio stream open: {}", url);
        emit("open", None);
        let (mut sink, mut stream) = ws.split();
        let b64 = base64::engine::general_purpose::STANDARD;
        loop {
            tokio::select! {
                msg = stream.next() => match msg {
                    Some(Ok(Message::Binary(b))) => emit("bin", Some(b64.encode(b))),
                    Some(Ok(Message::Text(t))) => emit("text", Some(t)),
                    Some(Ok(Message::Ping(p))) => { let _ = sink.send(Message::Pong(p)).await; }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => { tracing::info!("audio stream {}: {}", url, e); break; }
                    None => break,
                },
                cmd = rx.recv() => match cmd {
                    Some(Cmd::Send(t)) => { if sink.send(Message::Text(t)).await.is_err() { break; } }
                    Some(Cmd::Close) | None => { let _ = sink.send(Message::Close(None)).await; break; }
                },
            }
        }
        bridges().lock().unwrap().remove(&id);
        emit("close", None);
    });
    Ok(id)
}

/// Send a text message (the login ticket, pause/resume) on stream `id`.
#[tauri::command]
pub fn audio_send(id: u32, text: String) {
    if let Some(tx) = bridges().lock().unwrap().get(&id) {
        let _ = tx.send(Cmd::Send(text));
    }
}

/// Close stream `id`.
#[tauri::command]
pub fn audio_close(id: u32) {
    if let Some(tx) = bridges().lock().unwrap().remove(&id) {
        let _ = tx.send(Cmd::Close);
    }
}
