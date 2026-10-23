/// Wire protocol messages for CollabVNC
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u8,
    pub minor: u8,
}

impl ProtocolVersion {
    pub const V1: Self = Self { major: 1, minor: 0 };
}

impl Default for ProtocolVersion {
    fn default() -> Self {
        Self::V1
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeRequest {
    pub protocol_version: ProtocolVersion,
    pub client_id: String,
    pub client_capabilities: ClientCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientCapabilities {
    pub supports_cursor: bool,
    pub supports_chat: bool,
    pub supports_annotations: bool,
    pub supports_relay: bool,
}

impl Default for ClientCapabilities {
    fn default() -> Self {
        Self {
            supports_cursor: true,
            supports_chat: true,
            supports_annotations: true,
            supports_relay: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeResponse {
    pub protocol_version: ProtocolVersion,
    pub server_id: String,
    pub server_capabilities: ServerCapabilities,
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerCapabilities {
    pub max_clients: u32,
    pub supported_features: Vec<String>,
}

impl Default for ServerCapabilities {
    fn default() -> Self {
        Self {
            max_clients: 10,
            supported_features: vec![
                "cursor".to_string(),
                "chat".to_string(),
                "annotations".to_string(),
                "relay".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinSessionRequest {
    pub session_id: String,
    pub client_id: String,
    pub client_capabilities: ClientCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinSessionResponse {
    pub success: bool,
    pub message: String,
    pub session_info: Option<SessionInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub host: String,
    pub port: u16,
    pub display: String,
    pub connected_clients: Vec<ConnectedClient>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedClient {
    pub client_id: String,
    pub client_name: String,
    pub is_host: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VncFrame {
    pub frame_number: u64,
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorUpdate {
    pub client_id: String,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub hot_x: i16,
    pub hot_y: i16,
    pub data: Vec<u8>
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub client_id: String,
    pub client_name: String,
    pub message: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Annotation {
    pub id: String,
    pub client_id: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub text: String,
    pub color: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ControlMessage {
    #[serde(rename = "start_share")]
    StartShare { session_id: String },
    #[serde(rename = "stop_share")]
    StopShare { session_id: String },
    #[serde(rename = "pause_share")]
    PauseShare { session_id: String },
    #[serde(rename = "resume_share")]
    ResumeShare { session_id: String },
    #[serde(rename = "cursor_position")]
    CursorPosition { session_id: String, x: i16, y: i16 },
    #[serde(rename = "chat_message")]
    ChatMessage { session_id: String, message: String },
    #[serde(rename = "add_annotation")]
    AddAnnotation { session_id: String, annotation: Annotation },
    #[serde(rename = "remove_annotation")]
    RemoveAnnotation { session_id: String, annotation_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub connected: bool,
    pub session_id: Option<String>,
    pub client_id: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ping {
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pong {
    pub timestamp: i64,
    pub latency_ms: u64,
}