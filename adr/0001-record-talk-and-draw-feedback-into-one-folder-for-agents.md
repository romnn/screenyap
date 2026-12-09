# 1. screenyap records talk-and-draw feedback into one folder an agent can read

**Status:** accepted; item 7 amended by [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md); the feedback amended by [ADR 21](0021-a-chime-marks-a-recordings-start-and-stop.md), which adds a chime, [ADR 22](0022-a-recording-pill-shows-the-elapsed-time.md), which adds a recording pill, and [ADR 23](0023-a-key-hides-everything-screenyap-draws.md), which adds a key to hide them; the requirements amended by [ADR 27](0027-screenyap-recover-finishes-a-folder-whose-take-did-not-finish.md), which finishes a folder whose take did not finish; item 10 amended by [ADR 30](0030-a-failing-endpoint-is-asked-again-then-the-built-in-engine-transcribes.md), which also falls back when the endpoint fails; the requirements amended by [ADR 39](0039-a-recording-logs-clicks.md), which logs clicks · **Date:** 2026-12-04

## Context

Giving a coding agent design feedback on an app or website is slow when it has to be typed out or sent as screenshots one by one.
Talking through the UI while pointing at things is much faster, but agents such as Claude Code and Codex read text and images, not video.
As of 2026-12-04 no tool does the whole loop: Clipy records and logs drawing "moments" but cannot record on Linux and has no hold-to-draw rectangles or eraser, Point and Yap is macOS 26 only and records no video, OpenRecord has no drawing, and wayscriber and gromit-mpx draw but do not record.

## Decision

screenyap is a background daemon with one job, and it covers exactly these requirements:

1. A global key combination starts and stops a recording.
2. The recording holds the screen and the microphone, with the drawings burned into the video.
3. While a key is held, the mouse draws freehand on top of every window in a clearly visible color.
4. A rectangle tool draws boxes the same way.
5. Holding another key erases drawings, and a click clears them all.
6. When no drawing key is held, typing, clicking and scrolling reach applications as usual.
7. One shortcut records the full screen, a second one records the focused window.
8. A recording produces one folder with the full video, the timestamped transcript and a timestamped record of every drawing with a still frame, as described in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md).
9. When the folder is complete, its path is copied to the clipboard.
10. Transcription uses an OpenAI-compatible endpoint first and a built-in Whisper only when the endpoint is unavailable, as described in [ADR 8](0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md).
11. It runs on Linux under Wayland and X11, and on macOS.

Deliberately absent: an editor, uploads or share links, a recordings library, camera capture, system audio, a settings window, and any user interface beyond the overlay and notifications.
The tool stays small and fast rather than complete.

## Consequences

Every feature request is weighed against this list; anything outside it needs a new ADR.
The folder, not a service, is the interface to agents, so any agent that can read files and images can use a recording.

## References

- [PLAN.md](../PLAN.md)
- [Clipy](https://github.com/clipy-recorder/clipy), [Point and Yap](https://github.com/mfmaur/pointandyap), [OpenRecord](https://github.com/dorukgunes/openrecord), [wayscriber](https://github.com/devmobasa/wayscriber), [gromit-mpx](https://github.com/bk138/gromit-mpx)
