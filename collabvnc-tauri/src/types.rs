//! Type definitions for CollabVNC Tauri backend
//!
//! This module provides type definitions for the Tauri backend.

use serde::{Deserialize, Serialize};

/// Connection configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub host: String,
    pub port: u16,
    pub display: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub quality: String,
}

/// Annotation type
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
