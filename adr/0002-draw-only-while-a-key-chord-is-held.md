# 2. Drawing happens only while a key chord is held, and every other input goes to the apps

**Status:** accepted; a key added to the chord during a drag amended by [ADR 47](0047-a-key-added-to-a-chord-during-a-drag-changes-its-tool.md); the window chord amended by [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md), the recording keys superseded by [ADR 25](0025-a-double-tap-of-alt-records-the-screen.md) · **Date:** 2026-12-04

## Context

The recorded app must stay usable during a recording, so the overlay cannot take the mouse permanently.
A toggled drawing mode is hidden state that is easy to forget mid-recording, and then clicks meant for the app draw instead.
Separate rectangle and eraser modes would add more hidden state.

## Decision

Each tool is active only while its keys are down:

| Hold | Left-drag does |
| --- | --- |
| Ctrl | Freehand pen |
| Ctrl+Shift | Rectangle |
| Ctrl+Alt | Eraser: removes every drawing it touches |

A right-click while any drawing chord is held clears all drawings.
Releasing the chord hands the mouse back to the apps, and the drawings stay on screen until erased or cleared.

Super+Alt+R starts and stops a full-screen recording, and Super+Alt+W starts and stops a recording of the focused window.
GNOME leaves both chords unbound.

Rules that keep the handoff predictable:

- A drag belongs to whoever received its button press: releasing the chord mid-stroke finishes the stroke, and pressing the chord during a drag in an app leaves that drag to the app.
- Only key edges count, so a held recording chord cannot toggle twice through key repeat.
- When a keyboard disappears or the kernel reports dropped events, every key is treated as released.

Keys are observed, not swallowed ([ADR 4](0004-read-global-keys-from-evdev-on-linux-and-an-event-tap-on-macos.md)), so the focused app sees them too.
The defaults are chosen so that this is harmless: Ctrl alone does nothing in apps, and the recording chords are unbound.
All bindings are configurable.

## Consequences

During a recording, Ctrl+click and Ctrl+scroll draw instead of reaching the app; a user who needs them rebinds the pen.
Tapping Ctrl for a shortcut such as Ctrl+C briefly turns on drawing, which only shows as a cursor change.

## References

- [ADR 3](0003-each-platform-gets-its-own-small-native-overlay.md) for how the overlay takes the pointer.
