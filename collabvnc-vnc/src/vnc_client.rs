//! VNC client implementation
//!
//! High-level VNC client that wraps VncProtocol and exposes the shared
//! decoded framebuffer.

use anyhow::Result;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};

use crate::vnc_protocol::{
    InputEvent, SharedFramebuffer, TileQueue, VncClientConfig as ProtocolConfig, VncProtocol,
};

/// VNC client configuration
#[derive(Debug, Clone)]
pub struct VncClientConfig {
    pub host: String,
    pub port: u16,
    pub display: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub frame_rate: u32,
}

impl Default for VncClientConfig {
    fn default() -> Self {
        Self {
            host: "localhost".to_string(),
            port: 5900,
            display: ":0".to_string(),
            username: None,
            password: None,
            frame_rate: 30,
        }
    }
}

/// VNC client — connects, starts the decode loop, exposes the framebuffer.
pub struct VncClient {
    config: VncClientConfig,
    protocol: Option<VncProtocol>,
    framebuffer: Option<Arc<SharedFramebuffer>>,
    running: Arc<std::sync::atomic::AtomicBool>,
    pub width: u16,
    pub height: u16,
}

impl VncClient {
    pub fn new(config: VncClientConfig) -> Self {
        Self {
            config,
            protocol: None,
            framebuffer: None,
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            width: 0,
            height: 0,
        }
    }

    /// Connect to VNC server, perform handshake
    pub async fn connect(&mut self) -> Result<(u16, u16)> {
        info!(
            "Connecting to {}:{}{}",
            self.config.host, self.config.port, self.config.display
        );

        let mut protocol = VncProtocol::new(ProtocolConfig {
            host: self.config.host.clone(),
            port: self.config.port,
            display: self.config.display.clone(),
            username: self.config.username.clone(),
            password: self.config.password.clone(),
            frame_rate: self.config.frame_rate,
        });

        protocol.connect().await?;

        let (width, height) = protocol
            .server_init()
            .map(|s| (s.width, s.height))
            .unwrap_or((800, 600));

        self.width = width;
        self.height = height;
        self.framebuffer = protocol.framebuffer();
        self.protocol = Some(protocol);

        info!("VNC connected: {}x{}", width, height);
        Ok((width, height))
    }

    /// Set the input event channel (before calling start)
    pub fn set_input_channel(&mut self, rx: mpsc::UnboundedReceiver<InputEvent>) {
        if let Some(protocol) = &mut self.protocol {
            protocol.set_input_channel(rx);
        }
    }

    /// Enable browser-side decode passthrough (before calling start).
    pub fn set_tile_queue(&mut self, queue: Arc<TileQueue>) {
        if let Some(protocol) = &mut self.protocol {
            protocol.set_tile_queue(queue);
        }
    }

    /// Pause/resume channel for screen updates (before calling start); see
    /// `VncProtocol::set_pause_channel`.
    pub fn set_pause_channel(&mut self, rx: watch::Receiver<bool>) {
        if let Some(protocol) = &mut self.protocol {
            protocol.set_pause_channel(rx);
        }
    }

    /// Where to deliver clipboard text from the server (before calling start).
    pub fn set_clipboard_sink(&mut self, tx: mpsc::UnboundedSender<String>) {
        if let Some(protocol) = &mut self.protocol {
            protocol.set_clipboard_sink(tx);
        }
    }

    /// Desktop name reported by the server (available after `connect`).
    pub fn server_name(&self) -> Option<String> {
        self.protocol.as_ref().and_then(|p| p.server_name())
    }

    /// Start the decode loop and return the shared framebuffer.
    pub async fn start(&mut self) -> Result<Arc<SharedFramebuffer>> {
        if self.running.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Already running"));
        }
        self.running.store(true, std::sync::atomic::Ordering::Relaxed);

        let mut protocol = self
            .protocol
            .take()
            .ok_or_else(|| anyhow::anyhow!("Not connected — call connect() first"))?;

        let fb = self
            .framebuffer
            .clone()
            .ok_or_else(|| anyhow::anyhow!("No framebuffer"))?;

        let running = self.running.clone();

        // Spawn the protocol's decode loop in the background
        tokio::spawn(async move {
            if let Err(e) = protocol.start().await {
                error!("Protocol frame loop error: {}", e);
            }
            info!("VNC frame loop ended");
            running.store(false, std::sync::atomic::Ordering::Relaxed);
        });

        Ok(fb)
    }

    /// Shared framebuffer (available after `connect`).
    pub fn framebuffer(&self) -> Option<Arc<SharedFramebuffer>> {
        self.framebuffer.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub async fn stop(&mut self) {
        self.running.store(false, std::sync::atomic::Ordering::Relaxed);
        if let Some(mut protocol) = self.protocol.take() {
            let _ = protocol.disconnect().await;
        }
        info!("VNC client stopped");
    }

    pub async fn disconnect(&mut self) {
        self.stop().await;
    }
}

impl Drop for VncClient {
    fn drop(&mut self) {
        if self.running.load(std::sync::atomic::Ordering::Relaxed) {
            warn!("VncClient dropped without stopping — frame loop may keep running");
        }
    }
}
