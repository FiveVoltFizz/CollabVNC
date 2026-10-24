//! BGRA → NV12 on the GPU, with the D3D11 video processor.
//!
//! Every H.264 encoder takes NV12; only some take RGB. Doing the conversion
//! here, on the GPU's video engine, means any encoder — hardware or software —
//! gets the same input, and the colour matrix is ours: BT.709, limited range,
//! which is also what the stream says it is.

use anyhow::{bail, Context, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};

use super::gpu::Gpu;

/// NV12 frames in flight. An encoder may still be reading a frame after it
/// has accepted the next one, so each conversion writes the next in the ring.
const RING: usize = 6;

/// `D3D11_VIDEO_PROCESSOR_COLOR_SPACE` bitfield: Usage:1, RGB_Range:1,
/// YCbCr_Matrix:1, YCbCr_xvYCC:1, Nominal_Range:2.
const RGB_FULL: u32 = 0; // RGB_Range 0 = 0–255
const YUV_709_LIMITED: u32 = (1 << 2) | (1 << 4); // BT.709, Nominal_Range 16–235

pub struct Nv12 {
    vctx: ID3D11VideoContext,
    vp: ID3D11VideoProcessor,
    _en: ID3D11VideoProcessorEnumerator,
    input: ID3D11VideoProcessorInputView,
    ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

impl Nv12 {
    /// A converter from `src` (the composed BGRA frame, `width`×`height`,
    /// both even) to NV12 of the same size.
    pub fn new(gpu: &Gpu, src: &ID3D11Texture2D, width: u32, height: u32, fps: u32) -> Result<Self> {
        let vdev: ID3D11VideoDevice = gpu.device.cast().context("this GPU has no D3D11 video device")?;
        let vctx: ID3D11VideoContext = gpu.ctx.cast().context("no D3D11 video context")?;
        let rate = DXGI_RATIONAL { Numerator: fps.max(1), Denominator: 1 };
        // SAFETY: descriptors and out-pointers are valid for each call.
        unsafe {
            let en = vdev
                .CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: rate,
                    InputWidth: width,
                    InputHeight: height,
                    OutputFrameRate: rate,
                    OutputWidth: width,
                    OutputHeight: height,
                    Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                })
                .context("video processor")?;
            let bgra = en.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM).unwrap_or(0);
            let nv12 = en.CheckVideoProcessorFormat(DXGI_FORMAT_NV12).unwrap_or(0);
            if bgra & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 == 0
                || nv12 & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 == 0
            {
                bail!("the GPU's video processor can't convert BGRA to NV12");
            }
            let vp = vdev.CreateVideoProcessor(&en, 0).context("video processor")?;
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // No driver "enhancements": they'd change the picture.
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: RGB_FULL });
            vctx.VideoProcessorSetOutputColorSpace(&vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: YUV_709_LIMITED });

            let mut input = None;
            vdev.CreateVideoProcessorInputView(
                src,
                &en,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                    },
                },
                Some(&mut input),
            )
            .context("video processor input")?;

            let mut ring = Vec::with_capacity(RING);
            for _ in 0..RING {
                let tex = nv12_texture(gpu, width, height)?;
                let mut view = None;
                vdev.CreateVideoProcessorOutputView(
                    &tex,
                    &en,
                    &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                        },
                    },
                    Some(&mut view),
                )
                .context("video processor output")?;
                ring.push((tex, view.context("no output view")?));
            }
            Ok(Self { vctx, vp, _en: en, input: input.context("no input view")?, ring, next: 0 })
        }
    }

    /// Convert the current frame; returns the NV12 texture it went into.
    pub fn convert(&mut self, gpu: &Gpu) -> Result<ID3D11Texture2D> {
        let (tex, view) = &self.ring[self.next];
        self.next = (self.next + 1) % self.ring.len();
        // SAFETY: all-zero is an empty stream: null pointers, no views.
        let mut stream: D3D11_VIDEO_PROCESSOR_STREAM = unsafe { std::mem::zeroed() };
        stream.Enable = true.into();
        stream.pInputSurface = std::mem::ManuallyDrop::new(Some(self.input.clone()));
        let streams = [stream];
        let r = {
            let _lock = gpu.lock();
            // SAFETY: the processor and views are live; `streams` outlives the call.
            unsafe { self.vctx.VideoProcessorBlt(&self.vp, view, 0, &streams) }
        };
        let [mut stream] = streams;
        // SAFETY: release the reference cloned into the stream above.
        unsafe { std::mem::ManuallyDrop::drop(&mut stream.pInputSurface) };
        r.context("BGRA → NV12")?;
        Ok(tex.clone())
    }
}

fn nv12_texture(gpu: &Gpu, width: u32, height: u32) -> Result<ID3D11Texture2D> {
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        // Marked for the encoder where the driver allows it, so a hardware
        // encoder can read it without a copy.
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        ..Default::default()
    };
    let mut tex = None;
    // SAFETY: descriptor and out-pointer are valid for the calls.
    unsafe {
        if gpu.device.CreateTexture2D(&desc, None, Some(&mut tex)).is_err() {
            desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
            gpu.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .with_context(|| format!("a {width}x{height} NV12 texture"))?;
        }
    }
    tex.context("no NV12 texture")
}
