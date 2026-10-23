//! OS clipboard bridge. Runs `arboard` on a dedicated thread (its handle isn't
//! reliably Send across platforms), polls the system clipboard for changes, and
//! lets remote clients set it. Host changes are published on a `watch` channel.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tracing::{info, warn};

/// Handle for setting the OS clipboard from a remote client.
pub struct ClipboardBridge {
    set_tx: Sender<String>,
}

impl ClipboardBridge {
    /// Spawn the clipboard thread. Returns the bridge plus a receiver that
    /// fires whenever the *host* clipboard text changes.
    pub fn start() -> (Arc<ClipboardBridge>, watch::Receiver<String>) {
        let (watch_tx, watch_rx) = watch::channel(String::new());
        let (set_tx, set_rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || clip_thread(watch_tx, set_rx));
        (Arc::new(ClipboardBridge { set_tx }), watch_rx)
    }

    /// Set the OS clipboard to text received from a client.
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

    // Baseline: whatever's already on the clipboard (not broadcast).
    let mut last = cb.get_text().unwrap_or_default();

    loop {
        match set_rx.recv_timeout(Duration::from_millis(400)) {
            Ok(text) => {
                // Remote → host. Set, remember, and relay to other viewers.
                if text != last {
                    if cb.set_text(text.clone()).is_ok() {
                        last = text.clone();
                        let _ = watch_tx.send(text);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                // Poll the host clipboard for local changes.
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
