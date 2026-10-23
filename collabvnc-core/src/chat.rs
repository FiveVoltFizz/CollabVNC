//! Chat messages for CollabVNC
//!
//! This module defines chat-related types and structures.

use serde::{Deserialize, Serialize};

/// Chat message types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ChatMessage {
    /// Regular chat message
    #[serde(rename = "message")]
    Message {
        client_id: String,
        client_name: String,
        message: String,
        timestamp: i64,
    },
    /// System message
    #[serde(rename = "system")]
    System {
        message: String,
        timestamp: i64,
    },
    /// User joined
    #[serde(rename = "user_joined")]
    UserJoined {
        client_id: String,
        client_name: String,
        timestamp: i64,
    },
    /// User left
    #[serde(rename = "user_left")]
    UserLeft {
        client_id: String,
        client_name: String,
        timestamp: i64,
    },
    /// Session started
    #[serde(rename = "session_started")]
    SessionStarted {
        session_id: String,
        host_name: String,
        timestamp: i64,
    },
    /// Session ended
    #[serde(rename = "session_ended")]
    SessionEnded {
        session_id: String,
        reason: String,
        timestamp: i64,
    },
}

impl ChatMessage {
    /// Create a regular chat message
    pub fn message(client_id: String, client_name: String, message: String) -> Self {
        Self::Message {
            client_id,
            client_name,
            message,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a system message
    pub fn system(message: String) -> Self {
        Self::System {
            message,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a user joined message
    pub fn user_joined(client_id: String, client_name: String) -> Self {
        Self::UserJoined {
            client_id,
            client_name,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a user left message
    pub fn user_left(client_id: String, client_name: String) -> Self {
        Self::UserLeft {
            client_id,
            client_name,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a session started message
    pub fn session_started(session_id: String, host_name: String) -> Self {
        Self::SessionStarted {
            session_id,
            host_name,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a session ended message
    pub fn session_ended(session_id: String, reason: String) -> Self {
        Self::SessionEnded {
            session_id,
            reason,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }
}

/// Chat history entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatHistoryEntry {
    pub message: ChatMessage,
    pub delivered: bool,
    pub delivered_at: Option<i64>,
}

/// Chat room configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRoomConfig {
    pub enabled: bool,
    pub max_message_length: usize,
    pub max_history_size: usize,
    pub allow_private_messages: bool,
}

impl Default for ChatRoomConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_message_length: 1000,
            max_history_size: 100,
            allow_private_messages: true,
        }
    }
}

/// Chat room state
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRoomState {
    pub config: ChatRoomConfig,
    pub participants: Vec<ChatParticipant>,
    pub history: Vec<ChatHistoryEntry>,
}

/// Chat participant
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatParticipant {
    pub client_id: String,
    pub client_name: String,
    pub is_host: bool,
    pub joined_at: i64,
}
