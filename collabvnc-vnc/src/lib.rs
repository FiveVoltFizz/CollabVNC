//! VNC client implementation
//!
//! This module provides the VNC client for connecting to remote desktops.

pub mod agent;
pub mod vnc_client;
pub mod vnc_server;
pub mod vnc_protocol;

pub use vnc_client::VncClient;
pub use vnc_server::{
    set_jpeg_quality,
    encode_web_update, keep_alive, serve as serve_vnc, snapshot_update, InputClient, InputSink,
    NullInput, ServeOpts,
    Surface, SurfaceViewer, UpdateSnapshot, VncServer, VncServerConfig,
};
pub use vnc_protocol::{
    InputEvent, Rect, SharedFramebuffer, TileMsg, TileQueue, VncClientConfig, VncProtocol,
    VncState,
};