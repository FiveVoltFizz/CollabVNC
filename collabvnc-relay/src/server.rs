//! Relay server implementation
//!
//! This module provides the WebSocket relay server that handles
//! real-time collaboration between VNC clients.

use anyhow::Result;
use axum::{
    extract::{ws::WebSocket, WebSocketUpgrade},
    extract::State,
    response::IntoResponse,
    routing::get,
    Router,
};
use serde_json::from_str;
use collabvnc_core::{
    ControlMessage,
    ChatMessage,
    // Import Annotation from protocol module to avoid confusion with the enum
    protocol::Annotation as ProtocolAnnotation,
};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use crate::session::SessionManager;

/// Relay server configuration
#[derive(Debug, Clone)]
pub struct RelayServerConfig {
    pub host: String,
    pub port: u16,
    pub max_clients: u32,
}

impl Default for RelayServerConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 8080,
            max_clients: 10,
        }
    }
}

/// Relay server state
pub struct RelayServer {
    config: RelayServerConfig,
    session_manager: Arc<RwLock<SessionManager>>,
}

impl RelayServer {
    /// Create a new relay server
    pub fn new(config: RelayServerConfig) -> Self {
        Self {
            config,
            session_manager: Arc::new(RwLock::new(SessionManager::new())),
        }
    }

    /// Start the relay server
    pub async fn start(&self) -> Result<()> {
        info!("Starting relay server on {}:{}", self.config.host, self.config.port);

        let app = Router::new()
            .route("/ws", get(relay_handler))
            .with_state(self.session_manager.clone());

        let listener = tokio::net::TcpListener::bind(format!("{}:{}", self.config.host, self.config.port))
            .await?;

        info!("Relay server listening on {}", listener.local_addr()?);

        axum::serve(listener, app).await?;

        Ok(())
    }
}

/// WebSocket upgrade handler
async fn relay_handler(
    ws: WebSocketUpgrade,
    State(session_manager): State<Arc<RwLock<SessionManager>>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, session_manager))
}

/// Handle WebSocket connection
    async fn handle_socket(
        mut socket: WebSocket,
        session_manager: Arc<RwLock<SessionManager>>,
    ) {
    let client_id = uuid::Uuid::new_v4().to_string();
    info!("New WebSocket connection from client: {}", client_id);

    // Create channel for receiving messages from client
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    // Register WebSocket connection
    {
        let mut manager = session_manager.write().await;
        manager.register_websocket(client_id.clone(), tx);
    }

    // Handle incoming WebSocket messages
    while let Some(msg_result) = socket.recv().await {
        if let Ok(axum::extract::ws::Message::Text(text)) = msg_result {
            debug!("Received message from {}: {}", client_id, text);

            if let Ok(message) = from_str::<ControlMessage>(&text) {
                // Process message based on type
                match message {
                    ControlMessage::CursorPosition { session_id, x, y } => {
                        let manager = session_manager.read().await;
                        manager.broadcast_cursor(&session_id, &client_id, x, y).await;
                    }
                    ControlMessage::ChatMessage { session_id, message: msg } => {
                        let manager = session_manager.read().await;
                        manager.broadcast_chat(&session_id, &client_id, "Unknown", &msg).await;
                    }
                    ControlMessage::AddAnnotation { session_id, annotation } => {
                        let manager = session_manager.read().await;
                        manager.broadcast_annotation(&session_id, &client_id, &annotation).await;
                    }
                    _ => {
                        debug!("Unhandled message type: {:?}", message);
                    }
                }
            } else {
                warn!("Failed to parse message from {}: {}", client_id, text);
            }
        } else if msg_result.is_err() {
            let e = msg_result.unwrap_err();
            warn!("WebSocket error from {}: {}", client_id, e);
            break;
        } else {
            info!("Client {} disconnected", client_id);
            break;
        }
    }

    // Cleanup on disconnect
    {
        let mut manager = session_manager.write().await;
        manager.remove_websocket(&client_id);

        // Remove from clients map
        if let Some(session_id) = manager.get_clients_mut().remove(&client_id) {
            // Remove from session
            if let Some(session) = manager.get_sessions_mut().get_mut(&session_id) {
                session.connected_clients.retain(|c| c.client_id != client_id);

                // If no clients left, remove the session
                if session.connected_clients.is_empty() {
                    manager.get_sessions_mut().remove(&session_id);
                    info!("Session {} removed (no clients)", session_id);
                }
            }
        }
    }
}