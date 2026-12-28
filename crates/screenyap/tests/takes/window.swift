// A window that covers the screen with light and dark squares, and writes what the mouse does to it.
import AppKit

setvbuf(stdout, nil, _IOLBF, 0)

final class Squares: NSView {
    override func draw(_ dirty: NSRect) {
        let side = 8.0
        for row in 0...Int(bounds.height / side) {
            for column in 0...Int(bounds.width / side) {
                let shade = (row + column).isMultiple(of: 2) ? 0.93 : 0.4
                NSColor(srgbRed: shade, green: shade, blue: shade, alpha: 1).setFill()
                NSRect(x: Double(column) * side, y: Double(row) * side, width: side, height: side).fill()
            }
        }
        print("shown")
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) { print("pressed") }
    override func mouseUp(with event: NSEvent) { print("released") }
}

let app = NSApplication.shared
// Without focus, as the window key then asks for an area.
app.setActivationPolicy(.accessory)
let window = NSWindow(
    contentRect: NSScreen.main!.frame, styleMask: .borderless, backing: .buffered, defer: false)
window.contentView = Squares()
window.orderFrontRegardless()
app.run()
