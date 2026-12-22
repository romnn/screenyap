# 46. The X server gives the overlay the presses made with a tool chord

**Status:** accepted · **Date:** 2026-12-23 · **Amends:** how the overlay takes the pointer in X11 sessions in [ADR 11](0011-linux-draws-through-one-x11-overlay.md)

## Context

The overlay maps a transparent window over the screen once screenyap has read a tool chord from the keyboard, and the window catches the presses made after it shows.
A press before that goes to the app below, and the first stroke of every take did.
On a busy machine the key passes through several threads first, so more strokes were lost.

## Decision

- In an X11 session, during a take, the overlay asks the X server for every left and right press made with exactly a tool chord's modifiers, whatever locks are on.
  The server decides when the button goes down, and the modifiers it reports name the tool, so nothing depends on when screenyap hears of the keys.
- The window is still mapped while a chord is held, for the crosshair and so that scrolling does not reach the app.
- A chord that names a side of the keyboard, such as `RightCtrl`, keeps to the window alone, since the X server does not tell the sides apart.
- Under Wayland nothing changes: an X client gets no press meant for a Wayland window.
- A take starts only once the X server has the overlay and these requests, so drawing works when the chime plays.
- Motions are gathered between repaints, and a rectangle is painted only where it is by then: painted one by one, they piled up behind a fast mouse and the ink fell further behind for as long as it moved.

## Consequences

A stroke starts at its press however late the keys are read.
A program that has asked for the same presses keeps them, and the overlay then catches only those made once its window shows.
