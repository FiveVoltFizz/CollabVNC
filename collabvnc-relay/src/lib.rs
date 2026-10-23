//! Relay server for CollabVNC
//!
//! This module provides the WebSocket relay server that facilitates
//! real-time collaboration between VNC clients.

pub mod server;
pub mod session;

pub use server::RelayServer;
pub use session::SessionManager;