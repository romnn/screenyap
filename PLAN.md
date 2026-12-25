# screenyap: plan

screenyap records your screen and microphone while you talk through a UI and draw on it, and hands a coding agent one folder: the full video, an [AREC](https://arecformat.org/spec) document with the transcript and every drawing, and a still frame per drawing.
The decisions behind it are in [`adr/`](adr/); start with [ADR 1](adr/0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md) for the requirements and what is deliberately left out.

## The workflow

1. `screenyap` runs in the background.
2. A double tap of Alt records the full screen; Ctrl+Super+W records the focused window where the desktop names it, and otherwise an area you drag out ([ADR 12](adr/0012-window-recordings-record-the-focused-window-or-a-dragged-area.md)).
3. Use the app and talk. Hold Ctrl and drag to draw, Ctrl+Shift for a rectangle, Ctrl+Alt to erase; right-click while holding clears ([ADR 2](adr/0002-draw-only-while-a-key-chord-is-held.md)).
4. Press the same shortcut to stop. When the folder is complete its path is on the clipboard, ready to paste into Claude Code or Codex.

## Architecture in one paragraph

One daemon owns the recording: input ([ADR 4](adr/0004-read-global-keys-from-evdev-on-linux-and-an-event-tap-on-macos.md)), capture ([ADR 6](adr/0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md), [ADR 12](adr/0012-window-recordings-record-the-focused-window-or-a-dragged-area.md)), the folder ([ADR 7](adr/0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)) and transcription ([ADR 8](adr/0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md), [ADR 30](adr/0030-a-failing-endpoint-is-asked-again-then-the-built-in-engine-transcribes.md)).
A native overlay per platform owns the ink and reports finished drawings: on Linux the compositor's layer shell where there is one ([ADR 54](adr/0054-the-overlay-uses-the-layer-shell-where-the-compositor-offers-it.md)), and otherwise an X11 overlay that runs natively or through XWayland, with the GNOME Shell extension as an optional upgrade on GNOME ([ADR 11](adr/0011-linux-draws-through-one-x11-overlay.md)), and an `NSPanel` on macOS ([ADR 3](adr/0003-each-platform-gets-its-own-small-native-overlay.md)).
Everything that does not touch the platform is plain, unit-tested Rust: key bindings, the ink model, coordinate mapping, moment selection, the AREC writer and the transcription client.

## Milestones

1. **Wayland, developed on GNOME (done):** daemon, evdev input, the X11 overlay through XWayland and the optional GNOME Shell extension, portal capture and encoding, still frames, the AREC folder, clipboard.
2. **Transcription (done):** endpoint client, local Whisper fallback, both hearing only the speech.
3. **Window recordings (done):** the focused window through the extension, a dragged area otherwise.
4. **X11 sessions (done):** `ximagesrc` capture of the pointer's monitor, the focused window from the window manager, and a compositing manager required ([ADR 14](adr/0014-x11-sessions-record-the-pointers-monitor-and-need-a-compositing-manager.md)).
5. **macOS (built, awaiting its first run on a Mac):** the event tap, the `NSPanel` overlay, ScreenCaptureKit into `AVAssetWriter`, and `screenyap setup` for its permissions ([ADR 15](adr/0015-macos-routes-the-pointer-in-an-event-tap-and-writes-with-avassetwriter.md), [ADR 16](adr/0016-the-macos-overlay-draws-ink-as-core-animation-shape-layers.md), [ADR 17](adr/0017-the-macos-capture-writes-each-image-at-its-capture-time.md)); type-checked here, tested by the user on a Mac.
   The capture's frame timing is paused until it can be measured on a Mac; a review left these open in `platform/macos/capture.rs`:
    - **Backpressure:** while the writer is busy, a newer image replaces a waiting one, so images are lost; the review asks for a bounded queue that fails the take when it cannot drain.
    - **The end:** a stop less than two frames after the last frame ends the file early, and the last frame's duration is inferred rather than set to reach the stop.
    - **Clocks:** a stream whose synchronization clock is not the host clock fails the take instead of being converted, audio included.
    - **Surfaces:** the last image keeps its ScreenCaptureKit surface for repeats; the encoder should get a buffer screenyap owns.
    - **Frame rate:** frames are variable-rate and can land closer than 1/60 s, so the AREC's "60 frames per second" holds only roughly.
6. **CI end to end** on X11, Sway, GNOME Wayland and macOS ([ADR 10](adr/0010-ci-records-real-drawings-end-to-end-on-every-platform.md)), built up alongside each platform rather than at the end.

## Spikes and their results

- **XWayland handoff (done, headless GNOME Shell 50.1):** an override-redirect window stays on top, passes clicks through and is captured. Changing its input shape takes effect only at the next pointer motion, but mapping a second, transparent window under the pointer takes the next press within about 10 ms, and unmapping it returns the next click to the app; the app keeps its keyboard focus. Hence the ink and catch windows of [ADR 11](adr/0011-linux-draws-through-one-x11-overlay.md).
- **GNOME Shell extension (kept as an optional upgrade, headless GNOME Shell 50.1):** it draws, reports and clears ink with a Clutter grab while a chord is held, and names the focused window, but GNOME loads a new extension only after the next login, so it cannot be the first-use path. Both overlays record the same strokes alike at scale one; which feels better on a real fractionally scaled display is still to be compared.
- **Capture and folder (done, headless):** the portal stream through GStreamer gives an H.264 MP4 with the ink burned in. Each drawing's still and `frame_at_ms` match the decoded video, and no ink shows one frame before `started_ms`, even after an idle screen. The audio track starts at zero, and the document passes the AREC validator in strict mode. Stopping right after a drawing still records its frame, and Airtype transcribes the audio.
- **Capture cost (open):** the portal stream at 5120×2880 scaled to 2560×1440 and encoded by `x264enc` at 60 frames per second, on the real desktop.

## Settled questions

- **Ctrl stays the pen key.** Ctrl+click draws during a recording instead of reaching the app, which [ADR 2](adr/0002-draw-only-while-a-key-chord-is-held.md) accepts; a user who needs it rebinds the pen.
- **Keyboard access needs no logout.** `screenyap setup` grants it through a udev rule ([ADR 13](adr/0013-screenyap-setup-grants-keyboard-access-through-a-udev-rule.md)).
