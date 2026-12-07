// Draws the background of the .dmg window (660 × 400 points, the window
// size in tauri.conf.json) in the website's dark colours, with light cards
// behind the two icons for Finder's black labels: the Fusabit mark
// and wordmark, an arrow from the app (180, 190) to Applications (480, 190),
// and one line of help. Writes 1× and 2× PNGs; scripts/make-dmg-background.sh
// joins them into app/src-tauri/dmg-background.tiff.
//
//   swift scripts/make-dmg-background.swift <out-dir> <space-grotesk-700> <inter-500>
//
// The mark is drawn from the geometry of assets/fusabit-mark.svg (viewBox
// 64 × 64): a ring of radius 22, stroke 10, three segments from 12 o'clock
// clockwise, and the "F" with its blue bit.

import AppKit
import CoreText

let args = CommandLine.arguments
guard args.count == 4 else {
    FileHandle.standardError.write("usage: make-dmg-background.swift <out-dir> <display-font> <text-font>\n".data(using: .utf8)!)
    exit(64)
}
let outDir = URL(fileURLWithPath: args[1])

func color(_ hex: UInt32, _ alpha: CGFloat = 1) -> CGColor {
    CGColor(
        srgbRed: CGFloat((hex >> 16) & 0xFF) / 255,
        green: CGFloat((hex >> 8) & 0xFF) / 255,
        blue: CGFloat(hex & 0xFF) / 255,
        alpha: alpha)
}

// Dark theme tokens.
let bg = color(0x0B0D11)
let surface = color(0x14171D)
let line = color(0x262B35)
let text = color(0xF4F5F7)
let muted = color(0xA9AFBC)
let accent = color(0x2B5CFF)
let accentText = color(0x8FA9FF)
let segGrey = color(0x8A91A0)
// Light theme tokens, for the two cards: Finder draws the icon labels in
// black, which must be readable.
let lightBg = color(0xF6F7F9)
let lightLine = color(0xDCE0E7)

func font(_ path: String, _ size: CGFloat, fallback: NSFont.Weight) -> CTFont {
    if let data = try? Data(contentsOf: URL(fileURLWithPath: path)) as CFData,
        let descs = CTFontManagerCreateFontDescriptorsFromData(data) as? [CTFontDescriptor],
        let d = descs.first
    {
        return CTFontCreateWithFontDescriptor(d, size, nil)
    }
    FileHandle.standardError.write("note: could not load \(path); using the system font\n".data(using: .utf8)!)
    return NSFont.systemFont(ofSize: size, weight: fallback) as CTFont
}

/// Draws `s` with its baseline-centre or left edge at (x, y) (y up).
func draw(_ s: String, _ f: CTFont, _ c: CGColor, x: CGFloat, y: CGFloat, centred: Bool, in ctx: CGContext) {
    let attr = NSAttributedString(string: s, attributes: [
        NSAttributedString.Key(kCTFontAttributeName as String): f,
        NSAttributedString.Key(kCTForegroundColorAttributeName as String): c,
    ])
    let l = CTLineCreateWithAttributedString(attr)
    let w = CTLineGetTypographicBounds(l, nil, nil, nil)
    ctx.textPosition = CGPoint(x: centred ? x - CGFloat(w) / 2 : x, y: y)
    CTLineDraw(l, ctx)
}

/// The mark, `size` points wide, centred at (cx, cy) (y up).
func drawMark(_ ctx: CGContext, cx: CGFloat, cy: CGFloat, size: CGFloat) {
    let k = size / 64
    ctx.saveGState()
    // SVG space: origin top-left, y down.
    ctx.translateBy(x: cx - 32 * k, y: cy + 32 * k)
    ctx.scaleBy(x: k, y: -k)
    let r: CGFloat = 22
    let circumference = 2 * CGFloat.pi * r
    ctx.setLineWidth(10)
    ctx.setLineCap(.butt)
    for (offset, length, c) in [(0.0, 62.0, text), (64.7, 40.0, segGrey), (107.4, 28.0, accent)] {
        // From 12 o'clock, clockwise on screen (y down here).
        let a0 = -CGFloat.pi / 2 + CGFloat(offset) / circumference * 2 * .pi
        let a1 = a0 + CGFloat(length) / circumference * 2 * .pi
        ctx.setStrokeColor(c)
        ctx.addArc(center: CGPoint(x: 32, y: 32), radius: r, startAngle: a0, endAngle: a1, clockwise: false)
        ctx.strokePath()
    }
    // The "F": translate(33.4 32) scale(0.46) translate(-32 -32).
    ctx.translateBy(x: 33.4, y: 32)
    ctx.scaleBy(x: 0.46, y: 0.46)
    ctx.translateBy(x: -32, y: -32)
    func rect(_ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ c: CGColor) {
        ctx.setFillColor(c)
        ctx.addPath(CGPath(roundedRect: CGRect(x: x, y: y, width: w, height: h), cornerWidth: 3, cornerHeight: 3, transform: nil))
        ctx.fillPath()
    }
    rect(14, 10, 12, 44, text)
    rect(14, 10, 36, 12, text)
    rect(30, 30, 12, 12, accent)
    ctx.restoreGState()
}

func render(scale: CGFloat) -> Data {
    let (w, h): (CGFloat, CGFloat) = (660, 400)
    let cs = CGColorSpace(name: CGColorSpace.sRGB)!
    let ctx = CGContext(
        data: nil, width: Int(w * scale), height: Int(h * scale), bitsPerComponent: 8, bytesPerRow: 0,
        space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.scaleBy(x: scale, y: scale)
    // y up from here; Finder's y (down) is h - y.
    ctx.setFillColor(bg)
    ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))

    // Two light cards behind the icons, centred on them (Finder centres
    // the 128-point icons at y 190 and draws the black label under them,
    // to about y 282): from Finder y 100 to 306, so icon and label sit
    // inside with a margin all round.
    for cx in [180.0, 480.0] as [CGFloat] {
        let r = CGRect(x: cx - 88, y: h - 306, width: 176, height: 206)
        let p = CGPath(roundedRect: r, cornerWidth: 18, cornerHeight: 18, transform: nil)
        ctx.setFillColor(lightBg)
        ctx.addPath(p)
        ctx.fillPath()
        ctx.setStrokeColor(lightLine)
        ctx.setLineWidth(1)
        ctx.addPath(p)
        ctx.strokePath()
    }

    // The arrow from the app to Applications.
    let y = h - 190
    ctx.setStrokeColor(accentText)
    ctx.setLineWidth(4)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.move(to: CGPoint(x: 284, y: y))
    ctx.addLine(to: CGPoint(x: 370, y: y))
    ctx.strokePath()
    ctx.setFillColor(accentText)
    ctx.move(to: CGPoint(x: 378, y: y))
    ctx.addLine(to: CGPoint(x: 362, y: y + 11))
    ctx.addLine(to: CGPoint(x: 362, y: y - 11))
    ctx.closePath()
    ctx.fillPath()

    // The logo lockup at the top, and the help line at the bottom.
    let word = font(args[2], 26, fallback: .bold)
    let help = font(args[3], 13, fallback: .medium)
    let markSize: CGFloat = 40
    let wordWidth = CGFloat(CTLineGetTypographicBounds(
        CTLineCreateWithAttributedString(NSAttributedString(string: "fusabit", attributes: [
            NSAttributedString.Key(kCTFontAttributeName as String): word,
        ])), nil, nil, nil))
    let lockup = markSize + 10 + wordWidth
    let left = (w - lockup) / 2
    drawMark(ctx, cx: left + markSize / 2, cy: h - 50, size: markSize)
    draw("fusabit", word, text, x: left + markSize + 10, y: h - 50 - 9, centred: false, in: ctx)
    draw("Drag Fusabit Disks to Applications to install it.", help, muted, x: w / 2, y: 34, centred: true, in: ctx)

    let image = ctx.makeImage()!
    let rep = NSBitmapImageRep(cgImage: image)
    rep.size = NSSize(width: w, height: h)  // 72 dpi at 1×, 144 dpi at 2×
    return rep.representation(using: .png, properties: [:])!
}

try! render(scale: 1).write(to: outDir.appendingPathComponent("dmg-background.png"))
try! render(scale: 2).write(to: outDir.appendingPathComponent("dmg-background@2x.png"))
print("wrote dmg-background.png and dmg-background@2x.png to \(outDir.path)")
