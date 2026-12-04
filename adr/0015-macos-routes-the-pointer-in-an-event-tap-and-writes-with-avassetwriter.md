# 15. macOS routes the pointer in an event tap, names the focused window through Accessibility, and writes with AVAssetWriter

**Status:** accepted, its overlay painting amended by [ADR 16](0016-the-macos-overlay-draws-ink-as-core-animation-shape-layers.md) and its video timing by [ADR 17](0017-the-macos-capture-writes-each-image-at-its-capture-time.md) · **Date:** 2026-12-04 · **Amends:** the macOS parts of [ADR 3](0003-each-platform-gets-its-own-small-native-overlay.md), [ADR 4](0004-read-global-keys-from-evdev-on-linux-and-an-event-tap-on-macos.md), [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md), [ADR 9](0009-ship-a-single-cli-binary-per-platform.md) and [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md), and [ADR 13](0013-screenyap-setup-grants-keyboard-access-through-a-udev-rule.md) for macOS

## Context

A panel that stops ignoring mouse events when a chord goes down races the next click: the key reaches screenyap through one path and the click reaches WindowServer through another, so a click right after the chord can still land in the app, as [ADR 11](0011-linux-draws-through-one-x11-overlay.md) accepts on Linux.
On macOS one event tap sees keys and pointer events in a single ordered stream, and an active tap can claim an event before any app gets it.
The frontmost app's top window in the window list is not always the one with focus, such as when an inspector floats above the document.
`SCRecordingOutput` writes an MP4 without saying which sample is its time zero, while every time in the folder is a position in that file ([ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)).

## Decision

- **Input:** one active `CGEventTap` at the session level, on its own thread with a `CFRunLoop`, runs the key tracker in event order.
  Every key event passes through unchanged.
  While a drawing chord is held, a mouse-down, its drags and its mouse-up go to the overlay and not to the app; a drag that began in the app stays with the app.
  Releasing the chord finishes the stroke at once.
  The tap is re-enabled after the system disables it, and keys held at that moment count as released.
- **The platform owns the tool on every platform:** the key tracker moves from the daemon into each platform's input path, which reports recording toggles and finished drawings, and `end_drawing` is the barrier a stop waits for.
- **Overlay:** one borderless, non-activating `NSPanel` over the recorded display that never takes input and never hides on deactivation, above normal windows and alongside fullscreen ones; it paints what the tap routes to it with the shared `tiny-skia` ink.
- **Window recordings:** the frontmost app's `AXFocusedWindow`, with its position, size and title, cut to the display that holds most of it; without an answer the user drags out an area.
- **Capture:** ScreenCaptureKit on the display under the pointer, or the one holding the window or area, with `sourceRect` for crops and the microphone as its own output; one serial queue owns the stream, an `AVAssetWriter` (H.264 and AAC) and time zero, by the rule Linux uses.
  The queue repeats the last frame at each 60 fps tick the screen sends none, so idle screens still advance, and only frames the writer took feed the stills.
  Drawings are stamped on Core Media's host clock, which the stream's samples are brought onto.
- **The main thread:** `NSApplication` runs on it, as an accessory app, while the daemon runs on Tokio; `platform::block_on` is the one hook `main.rs` calls.
- **Permissions:** `screenyap setup` requests Accessibility, Screen Recording and Microphone access for the launch context that runs the daemon, and names what is missing; Accessibility covers both the active tap and the focused window.

## Consequences

The click right after a chord goes to the ink with no race, unlike on Linux.
Accessibility is a broader grant than Input Monitoring, and the tap sees every key and click while screenyap runs.
The backend is type-checked on Linux and tested on a Mac; the first native run checks permission attribution, both modifier sides, a stationary click in both directions, fullscreen windows, a secondary Retina display, and a stop right after a drawing.

## References

- [`CGEventTapCallBack`](https://developer.apple.com/documentation/coregraphics/cgeventtapcallback), [`kAXFocusedWindowAttribute`](https://developer.apple.com/documentation/applicationservices/kaxfocusedwindowattribute), [`SCStreamConfiguration.sourceRect`](https://developer.apple.com/documentation/screencapturekit/scstreamconfiguration/sourcerect), [`AVAssetWriter.startSession(atSourceTime:)`](https://developer.apple.com/documentation/avfoundation/avassetwriter/startsession(atsourcetime:))
