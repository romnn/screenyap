# 39. A recording logs clicks

**Status:** accepted · **Date:** 2026-12-09 · **Amends:** the requirements in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md) and the key moments in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md)

## Context

Feedback such as "when I click Settings, look at the layout change" is about what follows a click, but clicks were not recorded, so an agent had to scan the video frame by frame to find one ([#46](https://github.com/romnn/screenyap/issues/46)).
A click is a moment the speaker chose, as a drawing is, and its time alone says where in the video to look.
What each platform can see differs: macOS's event tap sees every press with its position; on Linux only evdev sees presses under every session, and it sees a mouse's buttons but not libinput's touchpad taps, and no position; GNOME Shell and an X11 session's X server can say where the pointer is, but only when asked, just after the press.

## Decision

Each press of a mouse button that reaches the apps during a take is a key moment with `source` `click`, at its time in the video, and is marked in the transcript among the lines of speech.
Keystrokes stay unlogged, and a press made with a drawing tool's chord held draws and is no click.

- A click carries its position as fractions of the frame where the desktop gives one: macOS from the press itself; Linux from GNOME Shell's extension, or an X11 session's X server, read just after the press and marked `approximate`; under XWayland without the extension, none, since the X server there sees the pointer only over its own windows.
- A click from before time zero, inside a hidden stretch, or outside the recorded part of the screen is left out, and so is one without a position when only a part of the screen is recorded.
- On Linux `screenyap setup` lets screenyap read mice as well as keyboards; reading mice is optional, and without it clicks go unseen while keys work as before.

## Consequences

An agent finds a click in the moments or the transcript and looks at the frames just after it.
On Linux an approximate position can name a neighboring control when the pointer moved on at once, and touchpad taps are missing; the document says both.
Clicks live in memory until the take is delivered, as drawings do, so a take recovered with `screenyap recover` has none.
