# 22. A recording pill shows the elapsed time

**Status:** accepted · **Date:** 2026-12-05 · **Amends:** the feedback in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

Once a recording starts, nothing on screen says that it runs or for how long; the chime of [ADR 21](0021-a-chime-marks-a-recordings-start-and-stop.md) marks only its start and stop.
An indicator on screen tells the user, but on Linux the capture records the screen as shown, so the indicator is in the video and the stills the agent reads.

## Decision

- A small dark pill with a red dot and the elapsed time, `M:SS` and `H:MM:SS` from an hour on, sits at the bottom center of the recorded area: the screen, the window or the dragged area.
  It ignores the pointer like the ink, and the ink draws above it.
  It counts from the moment the overlay shows and goes away as soon as the recording stops, while the drawings stay for the last still search.
- The X11 overlay paints it into its ink window, with the digits of the Inter font, under the SIL Open Font License, embedded in the binary; the release archive carries the font's license.
  The GNOME Shell extension draws it as Shell widgets in its own layer under the ink, in the system font with tabular digits, and keeps its own clock; `Begin` gives it the recorded area and answers whether the pill fits, and `HidePill` removes it at the stop.
  An area too narrow for the pill with a time of an hour or more goes without it, so it never outgrows the area.
- Its dot is a warm red with no blue, which the still search does not take for the ink's pink, and its dark capsule keeps it apart from the screen below.
- `recording.arec` tells the agent that the pill is screenyap's indicator, only for a take whose video shows it, which on macOS none does.
- macOS draws the same pill into a click-through panel of its own, which the capture's content filter excludes, so it is in neither the video nor the stills; the panel goes on screen still empty before the stream starts, so ScreenCaptureKit lists it as screenyap's own window, and the pill is drawn into it once the overlay shows; a pill ScreenCaptureKit does not list stays hidden.

## Consequences

On Linux the pill covers a strip at the bottom of every frame, which the agent is told to ignore.
The overlay wakes four times a second during a take to turn the time over, and repaints only the pill when it changes.
