// An app in front of all others whose window covers the screen with light and dark squares, and
// which writes what the mouse does to it.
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
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) { print("pressed") }
    override func mouseUp(with event: NSEvent) { print("released") }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let window = NSWindow(
    contentRect: NSScreen.main!.frame, styleMask: .borderless, backing: .buffered, defer: false)
window.contentView = Squares()
// Above the Dock, whose icons have the colors of the ink and of the recording pill.
window.level = .mainMenu
window.orderFrontRegardless()

// The app in front has no focused window, since a window without a title takes no focus, so
// screenyap's window key asks for an area.
NotificationCenter.default.addObserver(
    forName: NSApplication.didBecomeActiveNotification, object: nil, queue: nil
) { _ in print("shown") }
app.activate(ignoringOtherApps: true)
app.run()
