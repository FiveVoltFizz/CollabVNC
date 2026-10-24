//! The D3D11 device, and the displays as DXGI sees them.

use anyhow::{Context, Result};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, DXGI_ERROR_NOT_FOUND,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
    DXGI_MODE_ROTATION_ROTATE90,
};

/// One display attached to the desktop.
pub struct Output {
    pub adapter: IDXGIAdapter1,
    pub adapter_luid: LUID,
    pub adapter_name: String,
    pub output: IDXGIOutput1,
    /// Its rectangle on the virtual desktop, upright (after rotation).
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub rotation: DXGI_MODE_ROTATION,
}

impl Output {
    /// Clockwise quarter turns that take the duplicated image — always in the
    /// panel's native orientation — to how the display is shown.
    pub fn turns(&self, rotate_cw: bool) -> u32 {
        let t = match self.rotation {
            DXGI_MODE_ROTATION_ROTATE90 => 1,
            DXGI_MODE_ROTATION_ROTATE180 => 2,
            DXGI_MODE_ROTATION_ROTATE270 => 3,
            _ => 0,
        };
        // `--rotate-ccw`: for a display whose rotation is reported backwards.
        if !rotate_cw && t % 2 == 1 {
            4 - t
        } else {
            t
        }
    }

    pub fn rotation_degrees(&self) -> u32 {
        self.turns(true) * 90
    }
}

fn same_luid(a: LUID, b: LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

/// Every display attached to the desktop, in DXGI order: adapter by adapter,
/// output by output. That is the order `scrap` uses too, so a monitor index
/// means the same display on either capture path.
pub fn outputs() -> Result<Vec<Output>> {
    // SAFETY: plain DXGI enumeration; every object is reference counted.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
        let mut out = Vec::new();
        for a in 0.. {
            let adapter = match factory.EnumAdapters1(a) {
                Ok(v) => v,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e).context("EnumAdapters1"),
            };
            let ad = adapter.GetDesc1().context("adapter description")?;
            let adapter_name = wide(&ad.Description);
            for o in 0.. {
                let output = match adapter.EnumOutputs(o) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let d = output.GetDesc().context("output description")?;
                if !d.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Ok(output) = output.cast::<IDXGIOutput1>() else { continue };
                let r = d.DesktopCoordinates;
                out.push(Output {
                    adapter: adapter.clone(),
                    adapter_luid: ad.AdapterLuid,
                    adapter_name: adapter_name.clone(),
                    output,
                    x: r.left,
                    y: r.top,
                    w: (r.right - r.left).max(0) as u32,
                    h: (r.bottom - r.top).max(0) as u32,
                    rotation: d.Rotation,
                });
            }
        }
        Ok(out)
    }
}

fn wide(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// The D3D11 device everything runs on, on one adapter.
///
/// Multithread protection is on: the capture thread, the readback thread and
/// Media Foundation's encoder threads all use the one immediate context.
/// Multi-call sequences that set pipeline state take [`Gpu::lock`] so nothing
/// else can interleave.
pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    mt: ID3D11Multithread,
    pub luid: LUID,
    pub name: String,
}

impl Gpu {
    pub fn new(out: &Output) -> Result<Self> {
        let mut device = None;
        let mut ctx = None;
        // SAFETY: out-pointers are valid for the call; the adapter is live.
        unsafe {
            D3D11CreateDevice(
                &out.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[
                    D3D_FEATURE_LEVEL_11_1,
                    D3D_FEATURE_LEVEL_11_0,
                    D3D_FEATURE_LEVEL_10_1,
                    D3D_FEATURE_LEVEL_10_0,
                ]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .with_context(|| format!("no D3D11 video device on {}", out.adapter_name))?;
        }
        let device = device.context("D3D11CreateDevice returned no device")?;
        let ctx = ctx.context("D3D11CreateDevice returned no context")?;
        let mt: ID3D11Multithread = ctx.cast().context("ID3D11Multithread")?;
        // SAFETY: plain setter on a live object.
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
        Ok(Self { device, ctx, mt, luid: out.adapter_luid, name: out.adapter_name.clone() })
    }

    pub fn is_on(&self, out: &Output) -> bool {
        same_luid(self.luid, out.adapter_luid)
    }

    /// Hold the device's lock for a sequence of calls that must not
    /// interleave with another thread's.
    pub fn lock(&self) -> GpuLock<'_> {
        // SAFETY: balanced by `Leave` in the guard's drop.
        unsafe { self.mt.Enter() };
        GpuLock(&self.mt)
    }
}

pub struct GpuLock<'a>(&'a ID3D11Multithread);

impl Drop for GpuLock<'_> {
    fn drop(&mut self) {
        // SAFETY: pairs with the `Enter` in `Gpu::lock`.
        unsafe { self.0.Leave() };
    }
}
