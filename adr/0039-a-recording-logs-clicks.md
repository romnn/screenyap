# 39. A recording logs clicks

**Status:** accepted · **Date:** 2026-12-09 · **Amends:** the requirements in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md) and the key moments in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)

## Context

Feedback such as "when I click Settings, look at the layout change" is about what follows a click, but clicks were not recorded, so an agent had to scan the video frame by frame to find one ([#46](https://github.com/romnn/screenyap/issues/46)).
A click is a moment the speaker chose, as a drawing is, and its time says where in the video to look.
A click is a press the desktop delivered to an app; a press the overlay takes for drawing is none.
Only the part of the desktop that delivers presses knows which is which: macOS's event tap routes every press itself, and in an X11 session the overlay knows whether its catch window holds the pointer when the X server reports a press.
Under Wayland neither evdev, which sees every press but not where it went and orders it apart from the keys, nor GNOME Shell's extension, which sees only the presses its own layer takes, can tell.

## Decision

Each press of a mouse button that reaches an app during a take is a key moment with `source` `click`, at its time in the video and its place as fractions of the frame, and is marked in the transcript among the lines of speech.
Keystrokes stay unlogged.

- macOS reports the presses its event tap passes to the apps, with each press's own position.
- In an X11 session the overlay asks the X server for every press of buttons 1 to 3 (XInput 2.1 raw events on the root window, which arrive whatever holds the pointer) and reports one made while no tool's chord holds the pointer, with the pointer's position read just after it, marked `approximate`.
- Under Wayland no clicks are logged, until the compositor can say which presses went to the apps.
- A click from before time zero, inside a hidden stretch, or outside the recorded part of the screen is left out.
- The document says that clicks show only where screenyap can see them, so a take without click moments is not read as one without clicks.

## Consequences

An agent finds a click in the moments or the transcript and looks at the frames just after it.
In an X11 session a click's position can name a neighboring control when the pointer moved on at once, and a press in the moment the overlay takes or gives back the pointer can be judged wrongly.
Clicks live in memory until the take is delivered, as drawings do, so a take recovered with `screenyap recover` has none.
