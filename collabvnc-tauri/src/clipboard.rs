//! Local OS clipboard bridge for the desktop client. Mirrors the server's:
//! `arboard` on a dedicated thread, polling for local changes (published on a
//! `watch`) and accepting remote text to set the local clipboard.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tracing::{info, warn};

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
