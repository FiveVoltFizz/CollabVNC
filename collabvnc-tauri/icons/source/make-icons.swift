// Makes CollabVNC's app icons from the original artwork's ∞ logo.
//   swift make-icons.swift <artwork.png> <out-dir>   (make-icons.sh runs it)
// glyph.png: the ∞ alone, the layer of the macOS 26+ icon (AppIcon.icon).
// android-<dpi>.png: the ∞ alone, the Android adaptive icon's foreground.
// mac-<n>.png: Apple's icon grid (an 824/1024 continuous rounded square,
// centred, with a soft shadow); win-<n>.png: a tile that nearly fills.
import CoreGraphics; import ImageIO; import Foundation; import UniformTypeIdentifiers

let args = CommandLine.arguments
let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[1]) as CFURL, nil)!
let art = CGImageSourceCreateImageAtIndex(src, 0, nil)!
let out = URL(fileURLWithPath: args[2])

// The ∞ logo (white on black) in the original, top-down pixels, as a grey mask.
let crop = art.cropping(to: CGRect(x: 40, y: 170, width: 944, height: 514))!
let gray = CGContext(data: nil, width: crop.width, height: crop.height, bitsPerComponent: 8, bytesPerRow: 0,
                     space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)!
gray.setFillColor(gray: 0, alpha: 1); gray.fill(CGRect(x: 0, y: 0, width: crop.width, height: crop.height))
gray.draw(crop, in: CGRect(x: 0, y: 0, width: crop.width, height: crop.height))
let mask = gray.makeImage()!
// The same with the artwork's near-black background cut to nothing, so no
// faint box shows round the ∞ on a coloured or lighter tile.
let cleanMask: CGImage = {
    let w = crop.width, h = crop.height
    let c = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w,
                      space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)!
    c.draw(mask, in: CGRect(x: 0, y: 0, width: w, height: h))
    let px = c.data!.bindMemory(to: UInt8.self, capacity: w * h)
    for i in 0..<(w * h) { px[i] = UInt8(max(0, min(255, (Int(px[i]) - 48) * 255 / (255 - 48)))) }
    return c.makeImage()!
}()
let maskAspect = CGFloat(crop.width) / CGFloat(crop.height)

// A superellipse (n = 5), close to Apple's continuous-corner icon shape.
func squircle(_ r: CGRect, n: CGFloat = 5) -> CGPath {
    let p = CGMutablePath(); let a = r.width / 2, b = r.height / 2, cx = r.midX, cy = r.midY
    for i in 0...720 {
        let t = CGFloat(i) / 720 * 2 * .pi
        let c = cos(t), s = sin(t)
        let x = cx + a * (c < 0 ? -1 : 1) * pow(abs(c), 2 / n)
        let y = cy + b * (s < 0 ? -1 : 1) * pow(abs(s), 2 / n)
        i == 0 ? p.move(to: CGPoint(x: x, y: y)) : p.addLine(to: CGPoint(x: x, y: y))
    }
    p.closeSubpath(); return p
}

func render(size: Int, tile: CGRect, shape: CGPath, shadow: Bool, glyphWidth: CGFloat) -> CGImage {
    let s = CGFloat(size) / 1024
    let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.scaleBy(x: s, y: s)
    ctx.interpolationQuality = .high
    // The tile: a soft shadow, then a dark gradient, lighter at the top.
    ctx.saveGState()
    if shadow { ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 24, color: CGColor(gray: 0, alpha: 0.35)) }
    ctx.addPath(shape); ctx.setFillColor(CGColor(srgbRed: 0.09, green: 0.09, blue: 0.1, alpha: 1)); ctx.fillPath()
    ctx.restoreGState()
    ctx.saveGState(); ctx.addPath(shape); ctx.clip()
    let grad = CGGradient(colorsSpace: CGColorSpace(name: CGColorSpace.sRGB)!, colors: [
        CGColor(srgbRed: 0.20, green: 0.20, blue: 0.22, alpha: 1),
        CGColor(srgbRed: 0.05, green: 0.05, blue: 0.06, alpha: 1)] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(grad, start: CGPoint(x: 0, y: tile.maxY), end: CGPoint(x: 0, y: tile.minY), options: [])
    // A hairline highlight along the top edge, for depth.
    ctx.addPath(shape); ctx.setStrokeColor(CGColor(gray: 1, alpha: 0.10)); ctx.setLineWidth(6); ctx.strokePath()
    // Tiny sizes: just the two rings, which stay crisp where the logo's
    // details would blur.
    if size <= 24 {
        let r = tile.width * 0.2, y = tile.midY
        ctx.setStrokeColor(CGColor(gray: 1, alpha: 1)); ctx.setLineWidth(tile.width * 0.1)
        for x in [tile.midX - r, tile.midX + r] { ctx.strokeEllipse(in: CGRect(x: x - r, y: y - r, width: 2 * r, height: 2 * r)) }
        ctx.restoreGState()
        return ctx.makeImage()!
    }
    // The ∞, white, centred.
    let gw = tile.width * glyphWidth, gh = gw / maskAspect
    let g = CGRect(x: tile.midX - gw / 2, y: tile.midY - gh / 2, width: gw, height: gh)
    ctx.clip(to: g, mask: mask)
    ctx.setFillColor(CGColor(gray: 1, alpha: 1)); ctx.fill(g)
    ctx.restoreGState()
    return ctx.makeImage()!
}

func save(_ img: CGImage, _ name: String) {
    let d = CGImageDestinationCreateWithURL(out.appendingPathComponent(name) as CFURL, UTType.png.identifier as CFString, 1, nil)!
    CGImageDestinationAddImage(d, img, nil); CGImageDestinationFinalize(d)
}

// The ∞ alone, white on transparent, centred, glyphWidth of the width across.
func glyph(size: Int, glyphWidth: CGFloat, mask: CGImage = mask) -> CGImage {
    let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    let c = CGFloat(size) / 2, gw = CGFloat(size) * glyphWidth, gh = gw / maskAspect
    let g = CGRect(x: c - gw / 2, y: c - gh / 2, width: gw, height: gh)
    ctx.interpolationQuality = .high
    ctx.clip(to: g, mask: mask); ctx.setFillColor(CGColor(gray: 1, alpha: 1)); ctx.fill(g)
    return ctx.makeImage()!
}

// The layer of the macOS 26+ icon.
save(glyph(size: 1024, glyphWidth: 740.0 / 1024), "glyph.png")

// Android: the adaptive icon's foreground (and its themed-icon layer), on a
// 108 dp canvas. The launcher may crop to the 66 dp circle in the middle, so
// the ∞ fits inside it.
for (dpi, n) in [("mdpi", 108), ("hdpi", 162), ("xhdpi", 216), ("xxhdpi", 324), ("xxxhdpi", 432)] {
    save(glyph(size: n, glyphWidth: 0.53, mask: cleanMask), "android-\(dpi).png")
}

let macTile = CGRect(x: 100, y: 100, width: 824, height: 824)
for n in [16, 32, 64, 128, 256, 512, 1024] {
    save(render(size: n, tile: macTile, shape: squircle(macTile), shadow: true, glyphWidth: 0.74), "mac-\(n).png")
}
// Windows: the tile nearly fills; small sizes get a bigger ∞ to stay legible.
let winTile = CGRect(x: 24, y: 24, width: 976, height: 976)
let winShape = CGPath(roundedRect: winTile, cornerWidth: 200, cornerHeight: 200, transform: nil)
for n in [16, 20, 24, 32, 40, 48, 64, 128, 192, 256] {
    save(render(size: n, tile: winTile, shape: winShape, shadow: false, glyphWidth: n <= 32 ? 0.86 : 0.78), "win-\(n).png")
}
