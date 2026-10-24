//! DXGI Desktop Duplication: one display's image as a D3D11 texture.

use anyhow::{Context, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};

pub struct Duplicator {
    dup: IDXGIOutputDuplication,
}

impl Duplicator {
    pub fn new(output: &IDXGIOutput1, device: &ID3D11Device) -> Result<Self> {
        // SAFETY: plain calls on live objects.
        let dup = unsafe {
            // DuplicateOutput1 is the DPI-aware form, and lets us insist on
            // 8-bit BGRA even on an HDR display.
            let first = output
                .cast::<IDXGIOutput5>()
                .and_then(|o5| o5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]));
            match first {
                Ok(d) => d,
                Err(_) => output.DuplicateOutput(device).context(
                    "DXGI won't duplicate this display (it may belong to another GPU, or this is \
                     a Remote Desktop session)",
                )?,
            }
        };
        Ok(Self { dup })
    }

    /// Wait up to `timeout_ms` for the desktop image to change. `Ok(None)`
    /// when it didn't — including when only the mouse pointer moved. An error
    /// means the duplication is gone (mode change, secure desktop, GPU reset)
    /// and must be recreated.
    pub fn acquire(&self, timeout_ms: u32) -> Result<Option<Frame<'_>>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        // SAFETY: out-pointers valid for the call.
        match unsafe { self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) => return Err(e).context("desktop duplication lost"),
        }
        // From here the frame is held; `Frame`'s drop releases it, on every
        // path below too.
        let held = Held(&self.dup);
        if info.LastPresentTime == 0 {
            return Ok(None); // pointer-only update: the image is unchanged
        }
        let tex: ID3D11Texture2D = res.context("no desktop image")?.cast().context("desktop texture")?;
        Ok(Some(Frame { tex, _held: held }))
    }
}

struct Held<'a>(&'a IDXGIOutputDuplication);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        // SAFETY: pairs with the successful AcquireNextFrame that made this.
        let _ = unsafe { self.0.ReleaseFrame() };
    }
}

/// An acquired desktop image. Valid until dropped, which hands it back to
/// DXGI — so use it straight away.
pub struct Frame<'a> {
    pub tex: ID3D11Texture2D,
    _held: Held<'a>,
}
