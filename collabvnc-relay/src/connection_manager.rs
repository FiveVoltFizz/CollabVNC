//! Connection manager for CollabVNC
//!
//! This module manages client connections to the relay server.

use anyhow::Result;
use collabvnc_core::{ClientCapabilities, ConnectionStatus};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

/// Connection manager
pub struct ConnectionManager {
    connections: Arc<RwLock<HashMap<String, ConnectionInfo>>>,
}

/// Connection information
#[derive(Debug, Clone)]
pub struct ConnectionInfo {
    pub client_id: String,
    pub client_name: String,
    pub socket_addr: SocketAddr,
    pub capabilities: ClientCapabilities,
    pub connected_at: i64,
    pub last_heartbeat: i64,
    pub session_id: Option<String>,
}

impl ConnectionManager {
    /// Create a new connection manager
    pub fn new() -> Self {
        Self {
            connections: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Add a new connection
    pub async fn add_connection(
        &self,
        client_id: String,
        client_name: String,
        socket_addr: SocketAddr,
        capabilities: ClientCapabilities,
    ) -> Result<()> {
        debug!("Adding connection for client: {}", client_id);

        let mut connections = self.connections.write().await;

        if connections.contains_key(&client_id) {
            return Err(anyhow::anyhow!("Client already connected"));
        }

        let connection = ConnectionInfo {
            client_id: client_id.clone(),
            client_name,
            socket_addr,
            capabilities,
            connected_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            last_heartbeat: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            session_id: None,
        };

        connections.insert(client_id, connection);
        info!("Connection added for client: {}", client_id);

        Ok(())
    }

    /// Remove a connection
    pub async fn remove_connection(&self, client_id: &str) -> Result<()> {
        debug!("Removing connection for client: {}", client_id);

        let mut connections = self.connections.write().await;

        if !connections.contains_key(client_id) {
            return Err(anyhow::anyhow!("Client not connected"));
        }

        connections.remove(client_id);
        info!("Connection removed for client: {}", client_id);

        Ok(())
    }

    /// Update connection heartbeat
    pub async fn update_heartbeat(&self, client_id: &str) -> Result<()> {
        let mut connections = self.connections.write().await;

        if let Some(connection) = connections.get_mut(client_id) {
            connection.last_heartbeat = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
        }

        Ok(())
    }

    /// Update session for connection
    pub async fn update_session(&self, client_id: &str, session_id: Option<String>) -> Result<()> {
        let mut connections = self.connections.write().await;

        if let Some(connection) = connections.get_mut(client_id) {
            connection.session_id = session_id;
        }

        Ok(())
    }

    /// Get connection status
    pub async fn get_connection_status(&self, client_id: &str) -> Option<ConnectionStatus> {
        let connections = self.connections.read().await;

        if let Some(connection) = connections.get(client_id) {
            Some(ConnectionStatus {
                connected: true,
                session_id: connection.session_id.clone(),
                client_id: connection.client_id.clone(),
                error: None,
            })
        } else {
            None
        }
    }

    /// Get all connections
    pub async fn get_all_connections(&self) -> Vec<ConnectionInfo> {
        let connections = self.connections.read().await;
        connections.values().cloned().collect()
    }

    /// Get connections in session
    pub async fn get_connections_in_session(&self, session_id: &str) -> Vec<ConnectionInfo> {
        let connections = self.connections.read().await;
        connections
            .values()
            .filter(|c| c.session_id.as_deref() == Some(session_id))
            .cloned()
            .collect()
    }

    /// Check if client is connected
    pub async fn is_connected(&self, client_id: &str) -> bool {
        let connections = self.connections.read().await;
        connections.contains_key(client_id)
    }

    /// Get client info
    pub async fn get_client_info(&self, client_id: &str) -> Option<ConnectionInfo> {
        let connections = self.connections.read().await;
        connections.get(client_id).cloned()
    }

    /// Clean up stale connections
    pub async fn cleanup_stale_connections(&self, timeout_seconds: u64) -> Result<()> {
        let mut connections = self.connections.write().await;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        let stale_connections: Vec<String> = connections
            .values()
            .filter(|c| now - c.last_heartbeat > timeout_seconds as i64 * 1000)
            .map(|c| c.client_id.clone())
            .collect();

        for client_id in stale_connections {
            warn!("Cleaning up stale connection: {}", client_id);
            connections.remove(&client_id);
        }

        Ok(())
    }
}

impl Default for ConnectionManager {
    fn default() -> Self {
        Self::new()
    }
}
