# 39. A recording logs clicks

**Status:** accepted; the clicks of X11 sessions added by [ADR 49](0049-x11-sessions-log-the-presses-the-x-server-delivers-to-apps.md) · **Date:** 2026-12-09 · **Amends:** the requirements in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md) and the key moments in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)

## Context

Feedback such as "when I click Settings, look at the layout change" is about what follows a click, but clicks were not recorded, so an agent had to scan the video frame by frame to find one ([#46](https://github.com/romnn/screenyap/issues/46)).
A click is a moment the speaker chose, as a drawing is, and its time says where in the video to look.
A click is a press the desktop delivered to an app; a press the overlay takes for drawing is none.
Only the part of the desktop that delivers presses knows which is which, and macOS's event tap routes every press itself.

## Decision

Each press of a mouse button that reaches an app during a take is a key moment with `source` `click`, at its time in the video and its place as fractions of the frame, and is marked in the transcript among the lines of speech.
Keystrokes stay unlogged.

- macOS reports the presses its event tap passes to the apps, with each press's own position.
- Linux logs no clicks: neither evdev, which sees every press but not where it went, nor the X11 overlay's view of raw presses, which window-manager drags also produce, can tell, and under Wayland nothing can yet; recording the presses the X server delivers is [#83](https://github.com/romnn/screenyap/issues/83).
- A click from before time zero, inside a hidden stretch, or outside the recorded part of the screen is left out.
- At a stop the daemon takes the clicks already queued and no more, so a stream of clicks never holds the stop up.
- The document says that clicks show only where screenyap can see them, so a take without click moments is not read as one without clicks.

## Consequences

An agent finds a click in the moments or the transcript and looks at the frames just after it.
This has run only through CI, not on a Mac.
Clicks live in memory until the take is delivered, as drawings do, so a take recovered with `screenyap recover` has none.
