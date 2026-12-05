# 23. A key hides everything screenyap draws

**Status:** accepted · **Date:** 2026-12-05 · **Amends:** the keys in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

During a recording the drawings and the [recording pill](0022-a-recording-pill-shows-the-elapsed-time.md) cover part of the screen, and the user sometimes wants to see it as it is.
Clearing the drawings loses them, and stopping ends the recording.

## Decision

- `keys.hide`, <kbd>Super</kbd>+<kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>H</kbd> by default, hides the drawings and the pill during a recording and shows them again; outside a recording it does nothing.
  <kbd>Command</kbd>+<kbd>Option</kbd>+<kbd>H</kbd> is "Hide Others" on macOS, so the default adds <kbd>Shift</kbd>.
- Hiding puts the tool in use away, finishing a stroke in progress, and tool chords do nothing until the drawings show again; hiding makes no moment.
- Each overlay keeps its drawings while hidden: the X11 overlay unmaps its ink window, the GNOME Shell extension hides its layer (protocol 3), and macOS orders its panel out.
- The key reaches the daemon through the same ordered channel as the recording keys, and the take carries out the hide, which is where it will also pause the capture.

## Consequences

The video keeps recording while hidden; cutting the hidden stretch out of the video follows in a later change.
A still searched for a drawing finished just before hiding may not find the ink.
