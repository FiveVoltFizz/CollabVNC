//! Message handler for CollabVNC
//!
//! This module handles incoming messages from clients.

use anyhow::Result;
use collabvnc_core::{ControlMessage, HandshakeRequest, HandshakeResponse, JoinSessionRequest, JoinSessionResponse, Ping, Pong};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

/// Message handler
pub struct MessageHandler {
    relay_server: Arc<RelayServer>,
}

impl MessageHandler {
    /// Create a new message handler
    pub fn new(relay_server: Arc<RelayServer>) -> Self {
        Self { relay_server }
    }

    /// Handle incoming message
    pub async fn handle_message(
        &self,
        client_id: String,
        message: serde_json::Value,
    ) -> Result<Option<serde_json::Value>> {
        debug!("Handling message from client: {}", client_id);

        match message.get("type").and_then(|t| t.as_str()) {
            Some("handshake") => {
                let request: HandshakeRequest = serde_json::from_value(message)?;
                let response = self.relay_server.handle_handshake(client_id.clone(), request).await?;
                Ok(Some(serde_json::to_value(response)?))
            }
            Some("join_session") => {
                let request: JoinSessionRequest = serde_json::from_value(message)?;
                let response = self.relay_server.handle_join_session(client_id.clone(), request).await?;
                Ok(Some(serde_json::to_value(response)?))
            }
            Some("control") => {
                let control: ControlMessage = serde_json::from_value(message)?;
                self.relay_server.handle_control_message(client_id.clone(), control).await?;
                Ok(None)
            }
            Some("ping") => {
                let ping: Ping = serde_json::from_value(message)?;
                let pong = self.relay_server.handle_ping(client_id.clone(), ping).await?;
                Ok(Some(serde_json::to_value(pong)?))
            }
            Some("pong") => {
                debug!("Received pong from client: {}", client_id);
                Ok(None)
            }
            Some("vnc_frame") => {
                debug!("Received VNC frame from client: {}", client_id);
                // TODO: Process VNC frame
                Ok(None)
            }
            Some("cursor_update") => {
                debug!("Received cursor update from client: {}", client_id);
                // TODO: Process cursor update
                Ok(None)
            }
            Some("chat_message") => {
                debug!("Received chat message from client: {}", client_id);
                // TODO: Process chat message
                Ok(None)
            }
            Some("annotation") => {
                debug!("Received annotation from client: {}", client_id);
                // TODO: Process annotation
                Ok(None)
            }
            Some(other) => {
                warn!("Unknown message type: {}", other);
                Ok(None)
            }
            None => {
                error!("Invalid message: no type field");
                Ok(None)
            }
        }
    }
}
