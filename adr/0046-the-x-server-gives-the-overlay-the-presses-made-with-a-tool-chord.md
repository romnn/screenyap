# 46. The X server gives the overlay the presses made with a tool chord

**Status:** accepted; how often it paints amended by [ADR 55](0055-overlays-paint-at-most-once-per-shown-picture.md) · **Date:** 2026-12-23 · **Amends:** how the overlay takes the pointer in X11 sessions in [ADR 11](0011-linux-draws-through-one-x11-overlay.md)

## Context

The overlay maps a transparent window over the screen once screenyap has read a tool chord from the keyboard, and the window catches the presses made after it shows.
A press before that goes to the app below, and the first stroke of every take did.
On a busy machine the key passes through several threads first, so more strokes were lost.

## Decision

- In an X11 session, during a take, the overlay asks the X server for every left and right press made with exactly a tool chord's modifiers, with Caps Lock and Num Lock on or off.
  The server decides when the button goes down, and the modifiers it reports name the tool.
- Such a drag follows its own events until its release: it ends at the first of them whose modifiers are no longer its chord's, so letting go of the chord and pressing it again without moving changes nothing.
  What screenyap hears of the keys can be older than the press, so it never changes that drag.
- The window is still mapped while a chord is held, for the crosshair and so that scrolling does not reach the app.
- A chord that names a side of the keyboard, such as `RightCtrl`, keeps to the window alone, since the X server does not tell the sides apart.
  So does a press made with a lock other than Caps Lock and Num Lock on.
- Under Wayland nothing changes: an X client gets no press meant for a Wayland window.
- One switch says whether presses may draw: on once a take shows its overlay, and off while it is hidden and once it stops.
  Turning it off also ends a drag in progress and gives the pointer back at once.
  A take starts only once the switch is on, so drawing works when the chime plays.
- Motions are gathered between repaints, and a rectangle is painted only where it is by then: painted one by one, they piled up behind a fast mouse and the ink fell further behind for as long as it moved.

## Consequences

A stroke starts at its press however late the keys are read.
A press that another program has claimed on the whole screen stays with that program, whatever the overlay shows, and screenyap logs a warning.
A press with a chord's modifiers draws even while another key is held, as in the middle of a shortcut.
