# 49. X11 sessions log the presses the X server delivers to apps

**Status:** accepted · **Date:** 2026-12-24 · **Amends:** the clicks Linux logs in [ADR 39](0039-a-recording-logs-clicks.md)

## Context

A click is a press the desktop delivered to an app ([ADR 39](0039-a-recording-logs-clicks.md)), and Linux logged none, since neither evdev nor a view of the raw presses can tell where a press went ([#83](https://github.com/romnn/screenyap/issues/83)).
In an X11 session the X server decides that, and its RECORD extension reports both the presses a device makes and the events each client gets.

## Decision

- During a take in an X11 session, screenyap has the X server report every press and whom it is delivered to.
  A press is a click once a client gets it that is neither screenyap nor the window manager, at the time and place the device made it.
- The window manager is every connection of the process that owns the window named by `_NET_SUPPORTING_WM_CHECK`, since Mutter gets presses on another connection than that window's.
  Where the X server cannot name that process, the take logs no clicks rather than wrong ones.
- The X server cuts XInput's events, which most apps get, before the position, so the position comes from the device's own press, which has the same time.
- The events are asked for as one range of types, from the core press to XInput's events.
  With a range for each, X.Org 21.1 reports none of XInput's presses.
  What else the range holds, the keys that apps get through XInput included, is dropped as it is read, with only its kind looked at.
- This runs on a connection and a thread of its own.
  A take starts without waiting for it and ends it by shutting its connection down, so it holds up neither drawing nor a stop, and a take whose clicks fail goes on without them.
- Under Wayland no clicks are logged, since nothing tells which presses reach the apps.

## Consequences

A press that moves a window, draws, turns the wheel or lands on the empty desktop is no click.
Neither is one on a panel or menu that the window manager draws itself, as GNOME Shell does; those of other programs are clicks.
A touch that an app takes as a touch, rather than as a press, is not logged.
A program that watches presses on the whole screen counts as an app that gets them.
The connections are looked up when a take starts, so a window manager that restarts during it, on a desktop where that does not end the take, counts as an app until the next one.
On Xvfb, with about 400 pointer motions a second over a GTK app, the X server used no more processor time than without it, and a reader that stalled for four seconds cost it under 100 kB.
