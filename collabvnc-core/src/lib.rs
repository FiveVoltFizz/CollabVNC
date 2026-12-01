//! Core protocol types for CollabVNC
//!
//! This library provides the core protocol types and messages used by
//! the CollabVNC system.

pub mod protocol;
pub mod cursor;
pub mod chat;
pub mod annotation;
pub mod session;
pub mod collab_wire;
pub mod auth;
pub mod collab_conn;
pub mod theme;
pub mod version;

// Re-export specific types to avoid ambiguity
pub use protocol::{
    ProtocolVersion,
    HandshakeRequest,
    HandshakeResponse,
    ClientCapabilities,
    ServerCapabilities,
    JoinSessionRequest,
    JoinSessionResponse,
    SessionInfo,
    ConnectedClient,
    VncFrame,
    CursorUpdate,
    ChatMessage,
    ControlMessage,
    ConnectionStatus,
    Ping,
    Pong,
};

pub use cursor::{
    CursorShape,
    Cursor,
    CursorUpdateEvent,
    CursorVisibility,
    CursorPosition,
};

pub use chat::{
    ChatMessage as ChatMessageStruct,
    ChatRoomConfig,
    ChatRoomState,
    ChatParticipant,
};

pub use annotation::{
    Annotation as AnnotationEnum,
    AnnotationLayerConfig,
    AnnotationLayerState,
    AnnotationVisibility,
    AnnotationPermission,
};

pub use session::{
    SessionState,
    SessionInfo as SessionInfoStruct,
    ConnectedClient as ConnectedClientStruct,
    SessionConfig,
    SessionManager,
};