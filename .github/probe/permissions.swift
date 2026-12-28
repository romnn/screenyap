import ApplicationServices
import AVFoundation
import Cocoa
import ScreenCaptureKit

func key(_ code: CGKeyCode, _ down: Bool, _ flags: CGEventFlags) {
    let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)!
    event.flags = flags
    event.post(tap: .cghidEventTap)
    usleep(60_000)
}

func mouse(_ type: CGEventType, _ x: Double, _ y: Double) {
    CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: CGPoint(x: x, y: y), mouseButton: .left)!
        .post(tap: .cghidEventTap)
    usleep(20_000)
}

// A keyboard's own events also say which side a modifier is on.
let leftOption = CGEventFlags(rawValue: CGEventFlags.maskAlternate.rawValue | 0x20)
let leftControl = CGEventFlags(rawValue: CGEventFlags.maskControl.rawValue | 0x1)
func option() { key(58, true, leftOption); key(58, false, []) }

if CommandLine.arguments.contains("take") {
    option(); option()
    sleep(5)
    mouse(.mouseMoved, 200, 200)
    key(59, true, leftControl)
    mouse(.leftMouseDown, 200, 200)
    for step in 1...20 { mouse(.leftMouseDragged, 200 + Double(step) * 15, 200 + Double(step) * 10) }
    mouse(.leftMouseUp, 500, 400)
    key(59, false, [])
    sleep(2)
    option(); option()
    exit(0)
}

print("screen", CGPreflightScreenCaptureAccess(), "accessibility", AXIsProcessTrusted())
print("listen", CGPreflightListenEventAccess(), "post", CGPreflightPostEventAccess())
print("microphone", AVCaptureDevice.authorizationStatus(for: .audio).rawValue, AVCaptureDevice.default(for: .audio) as Any)

var seen = 0
let mask = CGEventMask(1 << CGEventType.flagsChanged.rawValue | 1 << CGEventType.leftMouseDown.rawValue)
let tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap, options: .defaultTap, eventsOfInterest: mask,
    callback: { _, _, event, _ in seen += 1; return Unmanaged.passUnretained(event) }, userInfo: nil)
print("tap", tap != nil)
if let tap {
    CFRunLoopAddSource(CFRunLoopGetCurrent(), CFMachPortCreateRunLoopSource(nil, tap, 0), .commonModes)
    DispatchQueue.global().async { option(); option() }
    CFRunLoopRunInMode(.defaultMode, 2, false)
    print("events seen", seen, "of 4")
}

let done = DispatchSemaphore(value: 0)
Task {
    do {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        print("displays", content.displays.map { "\($0.width)x\($0.height)" }, "windows", content.windows.count)
        let configuration = SCStreamConfiguration()
        let filter = SCContentFilter(display: content.displays[0], excludingWindows: [])
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: configuration)
        print("captured", image.width, image.height)
        let picture = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])!
        try picture.write(to: URL(fileURLWithPath: "screen.png"))
    } catch { print("capture failed", error) }
    done.signal()
}
print(done.wait(timeout: .now() + 20) == .success ? "answered" : "no answer: a dialog waits")
