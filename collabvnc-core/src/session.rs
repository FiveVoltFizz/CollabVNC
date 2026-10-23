//! Session management for CollabVNC
//!
//! This module defines session-related types and structures.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Session state
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state")]
pub enum SessionState {
    /// Session is being created
    #[serde(rename = "creating")]
    Creating,
    /// Session is active
    #[serde(rename = "active")]
    Active,
    /// Session is paused
    #[serde(rename = "paused")]
    Paused,
    /// Session is ending
    #[serde(rename = "ending")]
    Ending,
    /// Session has ended
    #[serde(rename = "ended")]
    Ended,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::Creating
    }
}

/// Session information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub host: String,
    pub port: u16,
    pub display: String,
    pub state: SessionState,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub max_clients: u32,
    pub connected_clients: Vec<ConnectedClient>,
}

/// Connected client information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedClient {
    pub client_id: String,
    pub client_name: String,
    pub is_host: bool,
    pub connected_at: i64,
    pub last_heartbeat: i64,
}

/// Session configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    pub max_clients: u32,
    pub allow_chat: bool,
    pub allow_annotations: bool,
    pub allow_cursor_sharing: bool,
    pub allow_relay: bool,
    pub session_timeout: u64,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            max_clients: 10,
            allow_chat: true,
            allow_annotations: true,
            allow_cursor_sharing: true,
            allow_relay: true,
            session_timeout: 3600,
        }
    }
}

/// Session manager
pub struct SessionManager {
    sessions: Arc<RwLock<HashMap<String, SessionInfo>>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn create_session(
        &self,
        session_id: String,
        host: String,
        port: u16,
        display: String,
        config: SessionConfig,
    ) -> Result<SessionInfo, anyhow::Error> {
        let mut sessions = self.sessions.write().await;

        if sessions.contains_key(&session_id) {
            return Err(anyhow::anyhow!("Session already exists"));
        }

        let session = SessionInfo {
            session_id: session_id.clone(),
            host,
            port,
            display,
            state: SessionState::Creating,
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            started_at: None,
            ended_at: None,
            max_clients: config.max_clients,
            connected_clients: Vec::new(),
        };

        sessions.insert(session_id.clone(), session.clone());
        Ok(session)
    }

    pub async fn get_session(&self, session_id: &str) -> Option<SessionInfo> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).cloned()
    }

    pub async fn join_session(
        &self,
        session_id: &str,
        client_id: String,
        client_name: String,
        is_host: bool,
    ) -> Result<SessionInfo, anyhow::Error> {
        let mut sessions = self.sessions.write().await;

        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| anyhow::anyhow!("Session not found"))?;

        if session.state != SessionState::Active {
            return Err(anyhow::anyhow!("Session is not active"));
        }

        if session.connected_clients.len() as u32 >= session.max_clients {
            return Err(anyhow::anyhow!("Session is full"));
        }

        let connected_client = ConnectedClient {
            client_id: client_id.clone(),
            client_name,
            is_host,
            connected_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            last_heartbeat: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        };

        session.connected_clients.push(connected_client);

        Ok(session.clone())
    }

    pub async fn leave_session(
        &self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, anyhow::Error> {
        let mut sessions = self.sessions.write().await;

        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| anyhow::anyhow!("Session not found"))?;

        session.connected_clients.retain(|c| c.client_id != client_id);

        if session.connected_clients.is_empty() && session.state == SessionState::Active {
            session.state = SessionState::Ended;
            session.ended_at = Some(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64);
        }

        Ok(session.clone())
    }

    pub async fn update_session_state(
        &self,
        session_id: &str,
        state: SessionState,
    ) -> Result<SessionInfo, anyhow::Error> {
        let mut sessions = self.sessions.write().await;

        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| anyhow::anyhow!("Session not found"))?;

        let is_active = state == SessionState::Active;
        let is_ended = state == SessionState::Ended;

        session.state = state;

        if is_active && session.started_at.is_none() {
            session.started_at = Some(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64);
        }

        if is_ended && session.ended_at.is_none() {
            session.ended_at = Some(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64);
        }

        Ok(session.clone())
    }

    pub async fn update_heartbeat(
        &self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, anyhow::Error> {
        let mut sessions = self.sessions.write().await;

        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| anyhow::anyhow!("Session not found"))?;

        for client in session.connected_clients.iter_mut() {
            if client.client_id == client_id {
                client.last_heartbeat = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as i64;
                break;
            }
        }

        Ok(session.clone())
    }

    pub async fn get_all_sessions(&self) -> Vec<SessionInfo> {
        let sessions = self.sessions.read().await;
        sessions.values().cloned().collect()
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<(), anyhow::Error> {
        let mut sessions = self.sessions.write().await;

        if !sessions.contains_key(session_id) {
            return Err(anyhow::anyhow!("Session not found"));
        }

        sessions.remove(session_id);
        Ok(())
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}
