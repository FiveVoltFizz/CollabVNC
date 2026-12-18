//! macOS host: an all-hardware capture → composite → encode pipeline.
//!
//!   display    CoreGraphics geometry — positions, sizes, the input mapping
//!   sck        ScreenCaptureKit capture: each display as GPU-resident
//!              IOSurface-backed pixel buffers, at full Retina resolution
//!   composite  Metal: several displays blitted into one frame on the GPU
//!   encode     VideoToolbox H.264 on the media engine, straight from the
//!              pixel buffer — no readback, no CPU colour conversion
//!   audio      the computer's sound (`--audio`), from a ScreenCaptureKit
//!              stream of its own that the screen capture never sees
//!
//! The video path never touches pixels on the CPU. The VNC and browser-tile
//! paths still need CPU pixels (they diff and compress tiles); they read the
//! same IOSurface, which on Apple silicon is unified memory, not a copy.
//!
//! Exposes the same API as the Windows `capture` module, which `main.rs` uses
//! under the same name.

pub mod audio;
mod composite;
mod display;
mod encode;
mod sck;
pub mod selftest;

pub use display::{display_count, layout, primary_dims, UNIFIED};
pub use sck::spawn_capture;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    /// `Boolean AXIsProcessTrusted(void)` — whether this process may post
    /// input events. (`Boolean` is an unsigned char.)
    fn AXIsProcessTrusted() -> u8;
}

/// Whether macOS lets this process inject mouse and keyboard events.
pub fn accessibility_trusted() -> bool {
    // SAFETY: takes no arguments and only reads the process's TCC state.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Without Accessibility, macOS drops injected input without any error, so a
/// viewer sees the screen but nothing they do reaches it. Say so at startup.
pub fn warn_if_input_blocked() {
    if !accessibility_trusted() {
        tracing::warn!(
            "Accessibility is not granted to this app, so remote mouse and keyboard input will \
             be silently ignored by macOS. Allow it in System Settings → Privacy & Security → \
             Accessibility, then restart the server."
        );
    }
}
