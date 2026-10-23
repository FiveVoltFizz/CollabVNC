//! Application state for CollabVNC
//!
//! This module provides the application state for the CollabVNC desktop client.

use collabvnc_relay::RelayServer;
use collabvnc_vnc::VncClient;
use collabvnc_vnc::VncServer;
use std::sync::Arc;
use tauri::State;

/// Application state
pub struct AppState {
    pub relay_server: Arc<RelayServer>,
    pub vnc_client: Arc<VncClient>,
    pub vnc_server: Arc<VncServer>,
}

impl AppState {
    /// Create a new application state
    pub fn new(
        relay_server: RelayServer,
        vnc_client: VncClient,
        vnc_server: VncServer,
    ) -> Self {
        Self {
            relay_server: Arc::new(relay_server),
            vnc_client: Arc::new(vnc_client),
            vnc_server: Arc::new(vnc_server),
        }
    }
}

/// Initialize application state
pub fn init_app_state() -> AppState {
    let relay_server = collabvnc_relay::RelayServer::new(
        collabvnc_relay::RelayServerConfig::default(),
    );

    let vnc_client = collabvnc_vnc::VncClient::new(
        collabvnc_vnc::VncClientConfig::default(),
    );

    let vnc_server = collabvnc_vnc::VncServer::new(
        collabvnc_vnc::VncServerConfig::default(),
    );

    AppState::new(relay_server, vnc_client, vnc_server)
}

/// Get relay server from state
pub fn get_relay_server(state: &State<AppState>) -> Arc<RelayServer> {
    state.relay_server.clone()
}

/// Get VNC client from state
pub fn get_vnc_client(state: &State<AppState>) -> Arc<VncClient> {
    state.vnc_client.clone()
}

/// Get VNC server from state
pub fn get_vnc_server(state: &State<AppState>) -> Arc<VncServer> {
    state.vnc_server.clone()
}
