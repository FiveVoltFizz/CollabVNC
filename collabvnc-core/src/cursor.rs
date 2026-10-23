//! Cursor types for CollabVNC
//!
//! This module defines cursor-related types and structures.

use serde::{Deserialize, Serialize};

/// Cursor shape types
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    /// Default cursor
    Default,
    /// Arrow cursor
    Arrow,
    /// I-beam cursor
    IBeam,
    /// Crosshair cursor
    Crosshair,
    /// Hand cursor
    Hand,
    /// Resize cursor (north)
    ResizeNorth,
    /// Resize cursor (south)
    ResizeSouth,
    /// Resize cursor (east)
    ResizeEast,
    /// Resize cursor (west)
    ResizeWest,
    /// Resize cursor (north-east)
    ResizeNorthEast,
    /// Resize cursor (north-west)
    ResizeNorthWest,
    /// Resize cursor (south-east)
    ResizeSouthEast,
    /// Resize cursor (south-west)
    ResizeSouthWest,
    /// Move cursor
    Move,
    /// Wait cursor
    Wait,
    /// Help cursor
    Help,
    /// Custom cursor (bitmap data provided separately)
    Custom,
}

impl Default for CursorShape {
    fn default() -> Self {
        Self::Default
    }
}

/// Cursor information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cursor {
    pub shape: CursorShape,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub hot_x: i16,
    pub hot_y: i16,
    /// Optional bitmap data for custom cursors
    pub bitmap: Option<Vec<u8>>,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            shape: CursorShape::Default,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            hot_x: 0,
            hot_y: 0,
            bitmap: None,
        }
    }
}

/// Cursor update event
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorUpdateEvent {
    pub client_id: String,
    pub cursor: Cursor,
    pub timestamp: i64,
}

/// Cursor visibility state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorVisibility {
    /// Cursor is visible
    Visible,
    /// Cursor is hidden
    Hidden,
}

/// Cursor position
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorPosition {
    pub client_id: String,
    pub x: i16,
    pub y: i16,
    pub timestamp: i64,
}
