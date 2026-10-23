//! Session management for CollabVNC
//!
//! This module provides session management for collaborative VNC sessions.

use anyhow::Result;
use collabvnc_core::{SessionInfo, ConnectedClient, ChatMessage};
use collabvnc_core::protocol::Annotation as ProtocolAnnotation;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

/// Session manager
pub struct SessionManager {
    sessions: HashMap<String, SessionInfo>,
    clients: HashMap<String, String>, // client_id -> session_id
    websockets: HashMap<String, tokio::sync::mpsc::UnboundedSender<String>>, // client_id -> websocket_sender
}

impl SessionManager {
    /// Create a new session manager
    pub fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            clients: HashMap::new(),
            websockets: HashMap::new(),
        }
    }

    /// Get sessions (for internal use)
    pub fn get_sessions(&self) -> &HashMap<String, SessionInfo> {
        &self.sessions
    }

    /// Get sessions (mutable)
    pub fn get_sessions_mut(&mut self) -> &mut HashMap<String, SessionInfo> {
        &mut self.sessions
    }

    /// Get clients (for internal use)
    pub fn get_clients(&self) -> &HashMap<String, String> {
        &self.clients
    }

    /// Get clients (mutable)
    pub fn get_clients_mut(&mut self) -> &mut HashMap<String, String> {
        &mut self.clients
    }

    /// Get websockets (for internal use)
    pub fn get_websockets(&self) -> &HashMap<String, tokio::sync::mpsc::UnboundedSender<String>> {
        &self.websockets
    }

    /// Create a new session
    pub async fn create_session(&mut self, session_id: String, host: String, port: u16, display: String) -> Result<SessionInfo> {
        let session = SessionInfo {
            session_id: session_id.clone(),
            host,
            port,
            display,
            connected_clients: vec![],
        };

        self.sessions.insert(session_id.clone(), session.clone());
        info!("Created session: {}", session_id);

        Ok(session)
    }

    /// Join a session
    pub async fn join_session(&mut self, session_id: &str, client_id: String, client_name: String) -> Result<SessionInfo> {
        if let Some(session) = self.sessions.get_mut(session_id) {
            let client = ConnectedClient {
                client_id: client_id.clone(),
                client_name,
                is_host: session.connected_clients.is_empty(),
            };

            session.connected_clients.push(client);
            self.clients.insert(client_id.clone(), session_id.to_string());

            info!("Client {} joined session {}", client_id, session_id);

            Ok(session.clone())
        } else {
            warn!("Session {} not found", session_id);
            Err(anyhow::anyhow!("Session not found"))
        }
    }

    /// Leave a session
    pub async fn leave_session(&mut self, client_id: &str) -> Result<()> {
        if let Some(session_id) = self.clients.remove(client_id) {
            if let Some(session) = self.sessions.get_mut(&session_id) {
                session.connected_clients.retain(|c| c.client_id != client_id);

                // If no clients left, remove the session
                if session.connected_clients.is_empty() {
                    self.sessions.remove(&session_id);
                    info!("Session {} removed (no clients)", session_id);
                }
            }

            info!("Client {} left session {}", client_id, session_id);
        }

        Ok(())
    }

    /// Get session info
    pub async fn get_session(&self, session_id: &str) -> Option<SessionInfo> {
        self.sessions.get(session_id).cloned()
    }

    /// Get all sessions
    pub async fn get_all_sessions(&self) -> Vec<SessionInfo> {
        self.sessions.values().cloned().collect()
    }

    /// Register WebSocket connection
    pub fn register_websocket(&mut self, client_id: String, sender: tokio::sync::mpsc::UnboundedSender<String>) {
        self.websockets.insert(client_id.clone(), sender);
        debug!("Registered WebSocket for client: {}", client_id);
    }

    /// Remove WebSocket connection
    pub fn remove_websocket(&mut self, client_id: &str) {
        self.websockets.remove(client_id);
        debug!("Removed WebSocket for client: {}", client_id);
    }

    /// Broadcast cursor position
    pub async fn broadcast_cursor(&self, session_id: &str, client_id: &str, x: i16, y: i16) {
        if let Some(session) = self.sessions.get(session_id) {
            if !session.connected_clients.is_empty() {
                let message = serde_json::json!({
                    "type": "cursor_position",
                    "session_id": session_id,
                    "client_id": client_id,
                    "x": x,
                    "y": y,
                });

                self.broadcast_to_session(session_id, &message).await;
            }
        }
    }

    /// Broadcast chat message
    pub async fn broadcast_chat(&self, session_id: &str, client_id: &str, client_name: &str, message: &str) {
        if let Some(session) = self.sessions.get(session_id) {
            if !session.connected_clients.is_empty() {
                let chat_message = ChatMessage {
                    client_id: client_id.to_string(),
                    client_name: client_name.to_string(),
                    message: message.to_string(),
                    timestamp: chrono::Utc::now().timestamp(),
                };

                let message = serde_json::json!({
                    "type": "chat_message",
                    "session_id": session_id,
                    "client_id": client_id,
                    "chat_message": chat_message,
                });

                self.broadcast_to_session(session_id, &message).await;
            }
        }
    }

    /// Broadcast annotation
    pub async fn broadcast_annotation(&self, session_id: &str, client_id: &str, annotation: &ProtocolAnnotation) {
        if let Some(session) = self.sessions.get(session_id) {
            if !session.connected_clients.is_empty() {
                let message = serde_json::json!({
                    "type": "add_annotation",
                    "session_id": session_id,
                    "client_id": client_id,
                    "annotation": annotation,
                });

                self.broadcast_to_session(session_id, &message).await;
            }
        }
    }

    /// Broadcast message to all clients in session
    async fn broadcast_to_session(&self, session_id: &str, message: &serde_json::Value) {
        // Get all client IDs in session
        if let Some(session) = self.sessions.get(session_id) {
            let client_ids: Vec<String> = session.connected_clients
                .iter()
                .map(|c| c.client_id.clone())
                .collect();

            // Broadcast to each client
            for client_id in client_ids {
                if let Some(sender) = self.websockets.get(&client_id) {
                    let message_str = message.to_string();
                    let _ = sender.send(message_str);
                }
            }
        }
    }
}