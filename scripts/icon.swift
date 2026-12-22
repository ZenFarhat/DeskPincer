// Draws the app icon and the menu bar icon from the shape in mark.png. Usage: swift scripts/icon.swift <icons-dir>
import AppKit
let dir = CommandLine.arguments[1]
func png(_ size: Int, _ name: String, _ draw: (CGFloat) -> Void) {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size, bitsPerSample: 8,
        samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    draw(CGFloat(size))
    NSGraphicsContext.restoreGraphicsState()
    try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: "\(dir)/\(name)"))
}
// The crab, as a black shape. Generated with Codex.
let mark = NSImage(contentsOfFile: "\(dir)/mark.png")!
func crab(in box: NSRect, _ color: NSColor) {
    let k = min(box.width / mark.size.width, box.height / mark.size.height)
    let size = NSSize(width: mark.size.width * k, height: mark.size.height * k)
    let r = NSRect(x: box.midX - size.width / 2, y: box.midY - size.height / 2, width: size.width, height: size.height)
    let context = NSGraphicsContext.current!
    context.imageInterpolation = .high
    context.cgContext.beginTransparencyLayer(auxiliaryInfo: nil)
    mark.draw(in: r)
    color.set()
    r.fill(using: .sourceIn)
    context.cgContext.endTransparencyLayer()
}
png(1024, "icon.png") { s in
    let r = NSRect(x: s * 0.09, y: s * 0.09, width: s * 0.82, height: s * 0.82)
    let bg = NSBezierPath(roundedRect: r, xRadius: s * 0.185, yRadius: s * 0.185)
    NSGradient(starting: NSColor(red: 0.07, green: 0.20, blue: 0.25, alpha: 1), ending: NSColor(red: 0.04, green: 0.11, blue: 0.16, alpha: 1))!.draw(in: bg, angle: -90)
    crab(in: r.insetBy(dx: s * 0.115, dy: s * 0.115), NSColor(red: 1.0, green: 0.72, blue: 0.30, alpha: 1))
}
png(44, "tray.png") { s in crab(in: NSRect(x: 2, y: 2, width: s - 4, height: s - 4), .black) }
