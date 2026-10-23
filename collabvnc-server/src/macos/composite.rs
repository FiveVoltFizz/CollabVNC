//! Metal compositing of several displays into one frame, on the GPU.
//!
//! In entire-desktop mode each display is its own ScreenCaptureKit stream, and
//! the clients expect one framebuffer laid out like the real desktop. This
//! blits every display's latest IOSurface into a single pixel buffer at its
//! position on the virtual desktop. A blit is a straight GPU copy: no shader,
//! and nothing touches the CPU. The result is again an IOSurface-backed pixel
//! buffer, so it goes to VideoToolbox exactly as a single display's frame does.
//!
//! Buffers are wrapped as Metal textures through `CVMetalTextureCache`, which
//! picks the right storage mode for the GPU — shared memory on Apple silicon,
//! managed on a discrete Intel GPU — so neither case needs special handling.

use std::ptr::{self, NonNull};

use anyhow::{anyhow, bail, Result};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_32BGRA, CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture,
    CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferPool,
};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLOrigin, MTLPixelFormat, MTLSize,
    MTLTexture,
};
use tracing::info;

/// One display's latest frame and where it goes in the composite.
pub struct Placed<'a> {
    pub frame: &'a CVPixelBuffer,
    pub x: usize,
    pub y: usize,
}

pub struct Compositor {
    _device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    cache: CFRetained<CVMetalTextureCache>,
    /// Output buffers, recreated whenever the composite size changes.
    pool: Option<(CFRetained<CVPixelBufferPool>, usize, usize)>,
    composites: u64,
}

impl Compositor {
    pub fn new() -> Result<Self> {
        let device = MTLCreateSystemDefaultDevice().ok_or_else(|| anyhow!("no Metal device"))?;
        let queue = device.newCommandQueue().ok_or_else(|| anyhow!("no Metal command queue"))?;
        let mut raw: *mut CVMetalTextureCache = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer.
        let status = unsafe {
            CVMetalTextureCache::create(None, None, &device, None, NonNull::from(&mut raw))
        };
        let cache = match NonNull::new(raw) {
            // SAFETY: a successful create hands back a +1 reference.
            Some(p) if status == 0 => unsafe { CFRetained::from_raw(p) },
            _ => bail!("CVMetalTextureCacheCreate failed (CVReturn {})", status),
        };
        info!(
            "Metal compositor on {} ({} memory)",
            device.name(),
            if device.hasUnifiedMemory() { "unified" } else { "discrete" }
        );
        Ok(Self { _device: device, queue, cache, pool: None, composites: 0 })
    }

    /// Blit every display into a fresh `width`×`height` frame. Returns once the
    /// GPU has finished, so the frame is safe to encode or read immediately.
    pub fn composite(
        &mut self,
        width: usize,
        height: usize,
        sources: &[Placed<'_>],
    ) -> Result<CFRetained<CVPixelBuffer>> {
        let out = self.new_frame(width, height)?;
        // The CVMetalTextures must outlive the GPU work that reads and writes
        // them, so they're all held here until after `waitUntilCompleted`.
        let mut keep: Vec<CFRetained<CVMetalTexture>> = Vec::with_capacity(sources.len() + 1);
        let dst = self.texture(&out, &mut keep)?;

        let cmd = self.queue.commandBuffer().ok_or_else(|| anyhow!("no Metal command buffer"))?;
        let blit = cmd.blitCommandEncoder().ok_or_else(|| anyhow!("no Metal blit encoder"))?;
        for s in sources {
            let src = self.texture(s.frame, &mut keep)?;
            // Clip to the composite: a display is never meant to overhang it,
            // but a blit outside the destination is invalid, not just wasted.
            let (sw, sh) = (CVPixelBufferGetWidth(s.frame), CVPixelBufferGetHeight(s.frame));
            if s.x >= width || s.y >= height {
                continue;
            }
            let w = sw.min(width - s.x);
            let h = sh.min(height - s.y);
            if w == 0 || h == 0 {
                continue;
            }
            // SAFETY: both textures are live and the regions are in bounds.
            unsafe {
                blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    &src,
                    0,
                    0,
                    MTLOrigin { x: 0, y: 0, z: 0 },
                    MTLSize { width: w, height: h, depth: 1 },
                    &dst,
                    0,
                    0,
                    MTLOrigin { x: s.x, y: s.y, z: 0 },
                );
            }
        }
        blit.endEncoding();
        cmd.commit();
        cmd.waitUntilCompleted();
        if cmd.status() != MTLCommandBufferStatus::Completed {
            let why = cmd.error().map(|e| e.localizedDescription().to_string());
            bail!("Metal composite failed: {}", why.unwrap_or_else(|| "unknown error".into()));
        }
        drop(keep);
        // The texture cache only frees textures it no longer needs when asked;
        // Apple recommends doing so periodically.
        self.composites += 1;
        if self.composites % 120 == 0 {
            self.cache.flush(0);
        }
        Ok(out)
    }

    /// A buffer from the pool, recreating the pool if the size changed.
    fn new_frame(&mut self, width: usize, height: usize) -> Result<CFRetained<CVPixelBuffer>> {
        if !matches!(self.pool, Some((_, w, h)) if w == width && h == height) {
            self.pool = Some((make_pool(width, height)?, width, height));
        }
        let pool = &self.pool.as_ref().expect("pool was just created").0;
        let mut raw: *mut CVPixelBuffer = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer.
        let status =
            unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut raw)) };
        match NonNull::new(raw) {
            // SAFETY: a successful create hands back a +1 reference.
            Some(p) if status == 0 => Ok(unsafe { CFRetained::from_raw(p) }),
            _ => bail!("CVPixelBufferPoolCreatePixelBuffer failed (CVReturn {})", status),
        }
    }

    /// Wrap a BGRA pixel buffer as a Metal texture, without copying it.
    fn texture(
        &self,
        frame: &CVPixelBuffer,
        keep: &mut Vec<CFRetained<CVMetalTexture>>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        let (w, h) = (CVPixelBufferGetWidth(frame), CVPixelBufferGetHeight(frame));
        let mut raw: *mut CVMetalTexture = ptr::null_mut();
        // SAFETY: `frame` is a live BGRA pixel buffer; `raw` a valid out-pointer.
        let status = unsafe {
            CVMetalTextureCache::create_texture_from_image(
                None,
                &self.cache,
                frame,
                None,
                MTLPixelFormat::BGRA8Unorm,
                w,
                h,
                0,
                NonNull::from(&mut raw),
            )
        };
        let tex = match NonNull::new(raw) {
            // SAFETY: a successful create hands back a +1 reference.
            Some(p) if status == 0 => unsafe { CFRetained::from_raw(p) },
            _ => bail!("CVMetalTextureCacheCreateTextureFromImage failed (CVReturn {})", status),
        };
        let mtl = CVMetalTextureGetTexture(&tex).ok_or_else(|| anyhow!("pixel buffer has no Metal texture"))?;
        keep.push(tex);
        Ok(mtl)
    }
}

/// A pool of IOSurface-backed, Metal-compatible BGRA buffers.
fn make_pool(width: usize, height: usize) -> Result<CFRetained<CVPixelBufferPool>> {
    let format = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
    let w = CFNumber::new_i64(width as i64);
    let h = CFNumber::new_i64(height as i64);
    // An (empty) IOSurface-properties entry is what makes the buffers
    // IOSurface-backed, which both Metal and VideoToolbox need.
    let iosurface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    let keys: [&CFString; 5] = unsafe {
        [
            kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferWidthKey,
            kCVPixelBufferHeightKey,
            kCVPixelBufferIOSurfacePropertiesKey,
            kCVPixelBufferMetalCompatibilityKey,
        ]
    };
    let values: [&CFType; 5] = [&format, &w, &h, &iosurface, CFBoolean::new(true)];
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);

    let mut raw: *mut CVPixelBufferPool = ptr::null_mut();
    // SAFETY: `raw` is a valid out-pointer.
    let status = unsafe {
        CVPixelBufferPool::create(None, None, Some(attrs.as_opaque()), NonNull::from(&mut raw))
    };
    match NonNull::new(raw) {
        // SAFETY: a successful create hands back a +1 reference.
        Some(p) if status == 0 => Ok(unsafe { CFRetained::from_raw(p) }),
        _ => bail!("CVPixelBufferPoolCreate failed (CVReturn {})", status),
    }
}
