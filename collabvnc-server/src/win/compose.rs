//! Places each display's image, upright, in one frame on the GPU.
//!
//! A pixel shader reads each source texel with `Load` — integer coordinates,
//! no filtering — so the frame is an exact copy, only rotated and moved.

use anyhow::{bail, Context, Result};
use windows::core::{s, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

use super::gpu::Gpu;

const HLSL: &str = r#"
Texture2D<float4> src : register(t0);
cbuffer Place : register(b0) {
    int2 origin;   // top-left of this display in the frame
    int2 size;     // its upright size
    uint turns;    // clockwise quarter turns from the source to upright
    uint3 pad;
};

// One triangle that covers the viewport.
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}

float4 ps(float4 pos : SV_Position) : SV_Target {
    int2 d = int2(pos.xy) - origin;
    int2 s = d;
    if (turns == 1)      s = int2(d.y, size.x - 1 - d.x);
    else if (turns == 2) s = int2(size.x - 1 - d.x, size.y - 1 - d.y);
    else if (turns == 3) s = int2(size.y - 1 - d.y, d.x);
    return float4(src.Load(int3(s, 0)).rgb, 1);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Place {
    origin: [i32; 2],
    size: [i32; 2],
    turns: u32,
    pad: [u32; 3],
}

pub struct Compositor {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    /// The composed frame. Its size is rounded up to even, which NV12 needs;
    /// the extra column or row stays black.
    pub target: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    pub width: u32,
    pub height: u32,
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    // SAFETY: the source pointer and length describe `HLSL`; out-pointers are
    // valid for the call.
    let r = unsafe {
        D3DCompile(
            HLSL.as_ptr().cast(),
            HLSL.len(),
            s!("compose.hlsl"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = r {
        let msg = errors
            .map(|b| {
                // SAFETY: the blob holds `GetBufferSize` bytes of text.
                let bytes = unsafe {
                    std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())
                };
                String::from_utf8_lossy(bytes).into_owned()
            })
            .unwrap_or_default();
        bail!("compiling the composite shader: {e} {msg}");
    }
    code.context("D3DCompile returned no code")
}

fn blob(b: &ID3DBlob) -> &[u8] {
    // SAFETY: the blob owns `GetBufferSize` bytes for as long as it lives.
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

impl Compositor {
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Result<Self> {
        let (width, height) = ((width + 1) & !1, (height + 1) & !1);
        let vsb = compile(s!("vs"), s!("vs_4_0"))?;
        let psb = compile(s!("ps"), s!("ps_4_0"))?;
        // SAFETY: descriptors and out-pointers are valid for each call.
        unsafe {
            let mut vs = None;
            gpu.device.CreateVertexShader(blob(&vsb), None, Some(&mut vs))?;
            let mut ps = None;
            gpu.device.CreatePixelShader(blob(&psb), None, Some(&mut ps))?;
            let mut cb = None;
            gpu.device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: std::mem::size_of::<Place>() as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut cb),
            )?;
            let mut target = None;
            gpu.device
                .CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: width,
                        Height: height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut target),
                )
                .with_context(|| format!("a {width}x{height} frame texture"))?;
            let target = target.context("no frame texture")?;
            let mut rtv = None;
            gpu.device.CreateRenderTargetView(&target, None, Some(&mut rtv))?;
            let rtv = rtv.context("no render target view")?;
            // Black wherever no display covers the frame.
            gpu.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            Ok(Self {
                vs: vs.context("no vertex shader")?,
                ps: ps.context("no pixel shader")?,
                cb: cb.context("no constant buffer")?,
                target,
                rtv,
                width,
                height,
            })
        }
    }

    /// Draw `src` — one display's image, in its native orientation — into the
    /// frame at (x, y), upright size `w`×`h`, turned `turns` quarter turns
    /// clockwise.
    pub fn draw(&self, gpu: &Gpu, src: &ID3D11Texture2D, x: i32, y: i32, w: u32, h: u32, turns: u32) -> Result<()> {
        let place = Place { origin: [x, y], size: [w as i32, h as i32], turns, pad: [0; 3] };
        let _lock = gpu.lock();
        // SAFETY: every view, shader and buffer is live; `place` outlives the
        // UpdateSubresource call that copies it.
        unsafe {
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            gpu.device
                .CreateShaderResourceView(src, None, Some(&mut srv))
                .context("a view of the desktop image")?;
            let c = &gpu.ctx;
            c.UpdateSubresource(&self.cb, 0, None, (&place as *const Place).cast(), 0, 0);
            c.IASetInputLayout(None);
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vs, None);
            c.PSSetShader(&self.ps, None);
            c.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            c.PSSetShaderResources(0, Some(&[srv]));
            c.OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: x as f32,
                TopLeftY: y as f32,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            c.Draw(3, 0);
            // Let go of the desktop image before DXGI takes it back.
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(None, None);
        }
        Ok(())
    }
}
