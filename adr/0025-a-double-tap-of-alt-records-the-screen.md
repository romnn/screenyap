# 25. A double tap of Alt starts and stops a screen recording

**Status:** accepted · **Date:** 2026-12-05 · **Supersedes:** the default recording keys in [ADR 2](0002-draw-only-while-a-key-chord-is-held.md) and the default hiding key in [ADR 23](0023-a-key-hides-everything-screenyap-draws.md)

## Context

Super+Alt+R, Super+Alt+W and Super+Alt+Shift+H take two hands or a stretch, so they are hard to type and to remember.
A key remapper sits between the keyboard and screenyap: xremap, for one, grabs the keyboard and can turn Alt+letter into Ctrl+letter in browsers only.
Super+Alt+R then reaches screenyap as Super+Ctrl+R outside a terminal and does nothing, and nothing in the log said whether a shortcut was recognized.
Keys are observed, not swallowed ([ADR 4](0004-read-global-keys-from-evdev-on-linux-and-an-event-tap-on-macos.md)), so the focused app sees every shortcut too, and Ctrl+letter is taken by apps almost everywhere.

## Decision

- A recording or hiding shortcut is a chord with a key, or one modifier tapped twice, written twice: `"Alt Alt"`.
- The defaults are the same on Linux and macOS:

  | Shortcut | Default | On macOS |
  | --- | --- | --- |
  | `record_screen` | Alt tapped twice | Option tapped twice |
  | `record_window` | Ctrl+Super+W | Ctrl+Command+W |
  | `hide` | Ctrl+Super+H | Ctrl+Command+H |

  The tool chords stay as ADR 2 sets them.
- A tap is a press of the modifier while no other key is down, released within 300 ms with no other key pressed in between.
  A double tap is two taps of the same key, the second pressed within 400 ms of the first's release; it acts on the second release, and a third tap starts a new double tap.
  On Linux both taps also come from the same keyboard; the macOS event tap cannot tell keyboards apart.
  Any other key, a keyboard reset, and on macOS a mouse click or Caps Lock, ends a double tap in progress.
- Each key event is timed on the monotonic clock as the platform reads it, before it can wait behind the overlay: as the keyboard's reader receives it on Linux, and as the event tap sees it on macOS.
- Each recognized shortcut is logged with what it does; other keys are never logged.

## Consequences

A bare Alt tap reaches the focused app as before: Firefox and VS Code show or hide their menu bar on each one.
On Linux screenyap reads keyboards only, so two quick Alt-clicks, such as adding two cursors in VS Code, can count as a double tap there.
Alt+letter shortcuts, Alt held for the eraser, and a remapper's Alt are no taps, since another key comes between the press and the release.
The new defaults change the keys of existing installs that set none; a config that names the old ones keeps them.
