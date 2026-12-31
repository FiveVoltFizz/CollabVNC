//! Local OS clipboard bridge for the client. Mirrors the server's:
//! `arboard` (desktop) or Tauri's clipboard plugin (Android) on a dedicated thread, polling for local changes (published on a
//! `watch`) and accepting remote text to set the local clipboard.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
#[cfg(desktop)]
use std::sync::mpsc::RecvTimeoutError;
#[cfg(desktop)]
use tracing::warn;
use tracing::info;

pub struct ClipboardBridge {
    set_tx: Sender<String>,
}

impl ClipboardBridge {
    pub fn start() -> (Arc<ClipboardBridge>, watch::Receiver<String>) {
        let (watch_tx, watch_rx) = watch::channel(String::new());
        let (set_tx, set_rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || clip_thread(watch_tx, set_rx));
        (Arc::new(ClipboardBridge { set_tx }), watch_rx)
    }

    /// Set the local clipboard to text received from the remote (ServerCutText).
    pub fn set(&self, text: String) {
        let _ = self.set_tx.send(text);
    }
}

/// The app, once it exists: on Android the clipboard is reached through
/// Tauri's clipboard plugin, which needs it. `AppState` (and with it this
/// bridge) is made before the app is, so the thread waits for `attach`.
#[cfg(mobile)]
static APP: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

/// Gives the clipboard thread the app (mobile; a no-op on desktop).
pub fn attach(_app: &tauri::AppHandle) {
    #[cfg(mobile)]
    let _ = APP.set(_app.clone());
}

/// Android: the same loop as desktop, through the plugin. Android lets an
/// app read the clipboard only while it's in front, so in the background the
/// read comes back empty and nothing is sent: a copy made in another app
/// reaches the host when you come back to CollabVNC.
#[cfg(mobile)]
fn clip_thread(watch_tx: watch::Sender<String>, set_rx: Receiver<String>) {
    use std::sync::mpsc::RecvTimeoutError;
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let app = loop {
        if let Some(a) = APP.get() {
            break a.clone();
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    info!("clipboard sync started");
    let read = || app.clipboard().read_text().ok().filter(|t| !t.is_empty());
    let mut last = read().unwrap_or_default();
    loop {
        match set_rx.recv_timeout(Duration::from_millis(700)) {
            Ok(text) => {
                if text != last && app.clipboard().write_text(text.clone()).is_ok() {
                    last = text;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(cur) = read() {
                    if cur != last {
                        last = cur.clone();
                        let _ = watch_tx.send(cur);
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(desktop)]
fn clip_thread(watch_tx: watch::Sender<String>, set_rx: Receiver<String>) {
    let mut cb = match arboard::Clipboard::new() {
        Ok(c) => c,
        Err(e) => {
            warn!("clipboard unavailable: {}", e);
            return;
        }
    };
    info!("clipboard sync started");
    let mut last = cb.get_text().unwrap_or_default();

    loop {
        match set_rx.recv_timeout(Duration::from_millis(400)) {
            Ok(text) => {
                if text != last && cb.set_text(text.clone()).is_ok() {
                    last = text; // don't echo this back out as a "local change"
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Ok(cur) = cb.get_text() {
                    if cur != last {
                        last = cur.clone();
                        let _ = watch_tx.send(cur);
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}
