# 23. A key hides everything screenyap draws

**Status:** accepted; the default key superseded by [ADR 25](0025-a-double-tap-of-alt-records-the-screen.md); the macOS recording amended by [ADR 40](0040-macos-cuts-the-hidden-stretch-too.md), which cuts the hidden stretch there too; the stills amended by [ADR 56](0056-the-frame-a-drawing-ends-on-can-be-its-still.md), where no later frame shows a drawing · **Date:** 2026-12-05 · **Amends:** the keys in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

During a recording the drawings and the [recording pill](0022-a-recording-pill-shows-the-elapsed-time.md) cover part of the screen, and the user sometimes wants to see it as it is.
Clearing the drawings loses them, and stopping ends the recording.

## Decision

- `keys.hide`, <kbd>Super</kbd>+<kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>H</kbd> by default, hides the drawings and the pill during a recording and shows them again; outside a recording it does nothing.
  <kbd>Command</kbd>+<kbd>Option</kbd>+<kbd>H</kbd> is "Hide Others" on macOS, so the default adds <kbd>Shift</kbd>.
- Hiding puts the tool in use away, finishing a stroke in progress, and tool chords do nothing until the drawings show again; hiding makes no moment.
- Each overlay keeps its drawings while hidden: the X11 overlay unmaps its ink window, the GNOME Shell extension hides its layer (protocol 3), and macOS orders its panel out.
- The key reaches the daemon through the same ordered channel as the recording keys, and the take carries out the hide.
- On Linux, while hidden the recording pauses: the stretch is cut out of the video and the audio.
  The capture's timeline owns the cuts: samples inside one are dropped and later ones move back by the time cut before them, so the moments, the stills and the transcript all use the cut timeline.
  Video is cut where the screen's frames enter the frame rate converter, before it can repeat a frame from inside a cut after it, and the stills and the encoder share those frames; audio keeps every sample outside a cut, joining what a cut inside one buffer leaves on either side.
  The cut starts once the ink is gone, so a drawing that hiding finishes keeps its moment and a failed hide cuts nothing, and it ends 80 ms after the overlay has painted the ink again, so the frames after it show the ink; drawing goes on only after that.
  A still search for a drawing before a cut stops at that cut.
  The pill's clock stands still while hidden, so it shows the video's time.
  Keeping on recording while hidden instead means leaving out the take's two calls on the capture.
- macOS keeps recording while hidden until its writer, which appends samples at host-clock times, cuts too ([#26](https://github.com/romnn/screenyap/issues/26)).

## Consequences

On Linux, whatever is said while hidden is not in the recording or its transcript; on macOS it is.
The frame or two between the ink going and the cut starting show the screen without it.
The splice is decided by timing, not by what the capture saw, so a frame or two after a resume may still show the screen without the ink or an image cached during the pause, and a still for a drawing finished within a frame of hiding may come from after the resume; [#28](https://github.com/romnn/screenyap/issues/28) records a design that closes this.
A still searched for a drawing finished just before hiding may find none, which the recording reports as a missing still.
