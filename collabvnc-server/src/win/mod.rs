//! Windows host: a GPU capture → composite → encode pipeline.
//!
//!   gpu       the D3D11 device on the adapter that drives the displays, and
//!             DXGI's view of the displays (positions, rotation)
//!   dupl      DXGI Desktop Duplication: each display's image as a D3D11
//!             texture, never copied to the CPU
//!   compose   a pixel shader that rotates each display upright and places it
//!             in one frame at its position on the desktop
//!   convert   the D3D11 video processor: BGRA → NV12 (BT.709) on the GPU
//!   mfenc     Media Foundation H.264: the GPU vendor's hardware encoder
//!             (NVENC, AMD VCN, Intel Quick Sync — whichever drives the
//!             displays) through one API, or Microsoft's software encoder
//!   pump      the capture thread tying them together, and the readback that
//!             feeds the VNC and browser-tile path
//!
//! The video path never touches pixels on the CPU. The VNC and tile paths
//! still need CPU pixels (they diff and compress tiles); they get a copy read
//! back from the GPU on their own thread, so they can't hold up the video.
//!
//! If any of this can't start — no D3D11 video support, displays split across
//! GPUs, Remote Desktop sessions — `main.rs` falls back to the `scrap` capture
//! in `capture.rs`.

mod compose;
mod convert;
mod dupl;
mod gpu;
mod mfenc;
pub mod audio;
mod pump;
pub mod selftest;
pub mod service;

pub use pump::spawn_capture;

/// A COM pointer moved to another thread. D3D11 (with multithread protection
/// on, see [`gpu::Gpu`]) and Media Foundation objects are free-threaded, but
/// the `windows` crate can't know that and marks every interface `!Send`.
pub(crate) struct Mt<T>(pub T);
// SAFETY: only used for free-threaded objects, as described above.
unsafe impl<T> Send for Mt<T> {}
// SAFETY: as above; every call through these objects is internally locked.
unsafe impl<T> Sync for Mt<T> {}

impl<T> std::ops::Deref for Mt<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// COM on this thread, in the multithreaded apartment. Media Foundation needs
/// it on every thread that calls into it.
pub(crate) fn com_init() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    // SAFETY: plain initialisation; S_FALSE (already initialised) is fine and
    // so is RPC_E_CHANGED_MODE — the implicit MTA still serves free-threaded
    // objects.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}
