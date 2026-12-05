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
- The key reaches the daemon through the same ordered channel as the recording keys, and the take carries out the hide.
- While hidden, the recording pauses: the stretch is cut out of the video and the audio.
  The capture's timeline owns the cuts: samples inside one are dropped, later ones move back by the time cut before them, and an audio buffer across a cut's edge keeps its samples outside it, so the moments, the stills and the transcript all use the cut timeline.
  The cut starts before the ink hides and ends after it shows again, so no frame shows it half hidden, and a still search for a drawing before a cut stops at the cut.
  The pill's clock stands still while hidden, so it shows the video's time.
  Keeping on recording while hidden instead means leaving out the take's two calls on the capture.
- macOS keeps recording while hidden until its writer, which appends samples at host-clock times, cuts too ([#26](https://github.com/romnn/screenyap/issues/26)).

## Consequences

Whatever is said while hidden is not in the recording or its transcript.
A still searched for a drawing finished just before hiding may find none, which the recording reports as a missing still.
