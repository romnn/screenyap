# 68. macOS leaves the recording pill out of the video

**Status:** accepted · **Date:** 2027-01-02 · **Amends:** macOS in [ADR 22](0022-a-recording-pill-shows-the-elapsed-time.md)

## Context

On Linux the recording pill is in the video and the stills, and `recording.arec` tells the agent to ignore it.
ScreenCaptureKit can leave single windows out of a capture, so on macOS only the user has to see it.

## Decision

- The pill of a take is an `NSPanel` of its own, below the ink's: it ignores the pointer, and shows on every Space and over full-screen apps.
  It looks as on Linux, in the system font, and shows the time of the video so far, which stands still in a cut.
- The panel is on screen, still empty, before the capture starts, and the filter that the stream starts with leaves it out.
  So no frame can show the pill, and nothing about a running stream changes.
- The panel stays on screen for the whole take.
  Only what is in it changes, as when the user hides the drawings.
- When macOS does not list the panel, the take goes without a pill.
- `recording.arec` says nothing about the pill.

## Consequences

The tests of whole takes on macOS look for the pill in a screenshot while a take runs, and check that the video and the stills are without it.
`NSWindow.sharingType` would not do, as ScreenCaptureKit does not heed it.
