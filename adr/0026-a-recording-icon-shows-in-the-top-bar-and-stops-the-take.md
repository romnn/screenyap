# 26. A recording icon shows in the top bar and stops the recording on a click

**Status:** accepted · **Date:** 2026-12-06 · **Amends:** the feedback in [ADR 1](0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md)

## Context

The [recording pill](0022-a-recording-pill-shows-the-elapsed-time.md) sits inside the recorded area, where it can be hidden ([ADR 23](0023-a-key-hides-everything-screenyap-draws.md)), and macOS shows none yet.
Desktops mark a running screen recording in the top bar, GNOME with its own screen-sharing indicator and macOS apps with a menu bar item, and a user with a hand on the mouse expects to stop it there.

## Decision

- While a recording runs, a red record icon shows in the GNOME top bar and the macOS menu bar; nothing shows while screenyap idles.
- A click on it stops the recording, as its key does.
- The daemon owns the icon's lifetime through the recording: it shows once the take has started and goes away first thing when the take stops, before the last still search, however the take stops.
  Hiding the drawings leaves it showing.
- Each take has a number, which its icon sends back on a click, so a click still on its way when its take has stopped never stops a later one.
- On GNOME the extension draws the icon: protocol 4 adds `ShowIndicator(take)`, `HideIndicator` and the `StopRequested(take)` signal, and the icon goes with the overlay when screenyap goes away.
  An older extension draws takes without the icon until the next login loads the update.
- On macOS a menu bar item with the `record.circle` symbol, tinted red, sends the click.
- The X11 overlay shows no icon.

## Consequences

A click on the icon while a drawing key is held draws instead, since the overlay has the pointer then.
On X11, and on GNOME before the extension's update loads, only the key stops a recording.
