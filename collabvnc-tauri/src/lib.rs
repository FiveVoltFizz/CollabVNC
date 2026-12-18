//! CollabVNC Tauri backend
//!
//! This module provides the Tauri backend for the CollabVNC application.

pub mod audio_bridge;
pub mod chrome;
pub mod clipboard;
pub mod collab;
pub mod commands;
pub mod types;

pub use commands::AppState;
