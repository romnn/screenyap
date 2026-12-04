# 10. CI records real drawings end to end on X11, GNOME Wayland and macOS

**Status:** accepted; amended by [ADR 11](0011-linux-draws-through-one-x11-overlay.md), whose GNOME job records with and without the extension · **Date:** 2026-12-04

## Context

Most of what can go wrong lives between components: the handoff of the pointer, the overlay reaching the capture, the time of a drawing matching the video, and the folder being complete.
Unit tests cannot see any of it, and the development machine runs only one of the platforms.

## Decision

CI runs the real binary on each platform and draws with injected input:

| Job | Session | Keyboard | Pointer |
| --- | --- | --- | --- |
| Linux X11 | Xvfb | uinput virtual keyboard, read through evdev | XTest |
| Linux GNOME Wayland | headless GNOME Shell with the extension and the portal | uinput virtual keyboard, read through evdev | Mutter's RemoteDesktop API |
| macOS | the runner's logged-in session | `CGEventPost` | `CGEventPost` |

Each job records a few seconds in which it draws a pen stroke and a rectangle, then checks that:

- `recording.arec` passes the AREC validator in strict mode;
- there is one `draw` moment per drawing, with the right tool and a bounding box where the drawing was made;
- the ink color is present inside the bounding box in the video frame at `frame_at_ms`, and absent before the drawing started;
- a click made with no chord held reached the app underneath.

A job that cannot capture, inject input or draw fails; none of them skips.
Transcription is tested against a local stub endpoint, and its fallback with the endpoint down.

## Consequences

The CI setup is part of the product: when a platform changes how capture or input works, the job breaks before a user does.
The jobs are slower than unit tests and run on every pull request regardless.

## References

- [ADR 3](0003-each-platform-gets-its-own-small-native-overlay.md), [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)
