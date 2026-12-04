import AppKit

let output = CommandLine.arguments[1]
let size = 1024
let image = NSImage(size: NSSize(width: size, height: size))
image.lockFocus()
let rect = NSRect(x: 50, y: 50, width: 924, height: 924)
let background = NSBezierPath(roundedRect: rect, xRadius: 204, yRadius: 204)
NSGradient(starting: NSColor(calibratedRed: 0.08, green: 0.35, blue: 0.34, alpha: 1),
           ending: NSColor(calibratedRed: 0.20, green: 0.58, blue: 0.51, alpha: 1))!.draw(in: background, angle: 70)
let attributes: [NSAttributedString.Key: Any] = [
    .font: NSFont.systemFont(ofSize: 620, weight: .semibold),
    .foregroundColor: NSColor(calibratedRed: 0.95, green: 0.98, blue: 0.94, alpha: 1)
]
let letter = NSAttributedString(string: "f", attributes: attributes)
let letterSize = letter.size()
letter.draw(at: NSPoint(x: (1024 - letterSize.width) / 2 - 12, y: (1024 - letterSize.height) / 2 + 6))
let sparkle = NSBezierPath()
sparkle.move(to: NSPoint(x: 738, y: 754))
sparkle.line(to: NSPoint(x: 759, y: 699))
sparkle.line(to: NSPoint(x: 814, y: 678))
sparkle.line(to: NSPoint(x: 759, y: 657))
sparkle.line(to: NSPoint(x: 738, y: 602))
sparkle.line(to: NSPoint(x: 717, y: 657))
sparkle.line(to: NSPoint(x: 662, y: 678))
sparkle.line(to: NSPoint(x: 717, y: 699))
sparkle.close()
NSColor(calibratedRed: 0.77, green: 0.91, blue: 0.74, alpha: 1).setFill()
sparkle.fill()
image.unlockFocus()
let bitmap = NSBitmapImageRep(data: image.tiffRepresentation!)!
try bitmap.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: output))
