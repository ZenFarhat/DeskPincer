// Draws the app icon and the menu bar icon. Usage: swift scripts/icon.swift <icons-dir>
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
// A pointer with a course line behind it.
func pointer(_ s: CGFloat, _ inset: CGFloat) -> NSBezierPath {
    let k = s - 2 * inset
    func p(_ x: CGFloat, _ y: CGFloat) -> NSPoint { NSPoint(x: inset + x * k, y: inset + y * k) }
    let b = NSBezierPath()
    b.move(to: p(0.92, 0.92)); b.line(to: p(0.08, 0.58)); b.line(to: p(0.44, 0.44)); b.line(to: p(0.58, 0.08)); b.close()
    b.lineJoinStyle = .round
    return b
}
png(1024, "icon.png") { s in
    let r = NSRect(x: s * 0.09, y: s * 0.09, width: s * 0.82, height: s * 0.82)
    let bg = NSBezierPath(roundedRect: r, xRadius: s * 0.185, yRadius: s * 0.185)
    NSGradient(starting: NSColor(red: 0.07, green: 0.20, blue: 0.27, alpha: 1), ending: NSColor(red: 0.04, green: 0.11, blue: 0.16, alpha: 1))!.draw(in: bg, angle: -90)
    NSColor(red: 1.0, green: 0.72, blue: 0.30, alpha: 1).setFill()
    pointer(s, s * 0.28).fill()
}
png(44, "tray.png") { s in NSColor.black.setFill(); pointer(s, s * 0.14).fill() }
