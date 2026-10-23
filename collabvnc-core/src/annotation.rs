//! Annotations for CollabVNC
//!
//! This module defines annotation-related types and structures.

use serde::{Deserialize, Serialize};

/// Annotation types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Annotation {
    /// Text annotation
    #[serde(rename = "text")]
    Text {
        id: String,
        client_id: String,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        text: String,
        color: String,
        font_size: u32,
        timestamp: i64,
    },
    /// Rectangle annotation
    #[serde(rename = "rectangle")]
    Rectangle {
        id: String,
        client_id: String,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: String,
        border_width: u32,
        timestamp: i64,
    },
    /// Line annotation
    #[serde(rename = "line")]
    Line {
        id: String,
        client_id: String,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: String,
        width: u32,
        timestamp: i64,
    },
    /// Arrow annotation
    #[serde(rename = "arrow")]
    Arrow {
        id: String,
        client_id: String,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: String,
        width: u32,
        timestamp: i64,
    },
    /// Freehand drawing annotation
    #[serde(rename = "freehand")]
    Freehand {
        id: String,
        client_id: String,
        points: Vec<(i32, i32)>,
        color: String,
        width: u32,
        timestamp: i64,
    },
}

impl Annotation {
    /// Create a text annotation
    pub fn text(
        id: String,
        client_id: String,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        text: String,
        color: String,
        font_size: u32,
    ) -> Self {
        Self::Text {
            id,
            client_id,
            x,
            y,
            width,
            height,
            text,
            color,
            font_size,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a rectangle annotation
    pub fn rectangle(
        id: String,
        client_id: String,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        color: String,
        border_width: u32,
    ) -> Self {
        Self::Rectangle {
            id,
            client_id,
            x,
            y,
            width,
            height,
            color,
            border_width,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a line annotation
    pub fn line(
        id: String,
        client_id: String,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: String,
        width: u32,
    ) -> Self {
        Self::Line {
            id,
            client_id,
            x1,
            y1,
            x2,
            y2,
            color,
            width,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create an arrow annotation
    pub fn arrow(
        id: String,
        client_id: String,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: String,
        width: u32,
    ) -> Self {
        Self::Arrow {
            id,
            client_id,
            x1,
            y1,
            x2,
            y2,
            color,
            width,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }

    /// Create a freehand drawing annotation
    pub fn freehand(
        id: String,
        client_id: String,
        points: Vec<(i32, i32)>,
        color: String,
        width: u32,
    ) -> Self {
        Self::Freehand {
            id,
            client_id,
            points,
            color,
            width,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
        }
    }
}

/// Annotation layer configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnotationLayerConfig {
    pub enabled: bool,
    pub max_annotations: usize,
    pub max_annotation_size: usize,
    pub allow_private_annotations: bool,
}

impl Default for AnnotationLayerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_annotations: 100,
            max_annotation_size: 10000,
            allow_private_annotations: true,
        }
    }
}

/// Annotation layer state
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnotationLayerState {
    pub config: AnnotationLayerConfig,
    pub annotations: Vec<Annotation>,
    pub active_annotation: Option<String>,
}

/// Annotation visibility state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnnotationVisibility {
    /// All annotations are visible
    All,
    /// Only host annotations are visible
    HostOnly,
    /// Only client annotations are visible
    ClientOnly,
    /// No annotations are visible
    None,
}

/// Annotation permission
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnnotationPermission {
    /// Can view all annotations
    ViewAll,
    /// Can view host annotations only
    ViewHost,
    /// Can view client annotations only
    ViewClient,
    /// Cannot view any annotations
    None,
}
