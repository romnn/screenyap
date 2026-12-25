# 24. A take uses any GNOME Shell extension that can draw it, and says when none can

**Status:** accepted; amended by [ADR 52](0052-a-screen-recording-under-wayland-shows-the-monitor-in-use.md), under which the X11 overlay draws a take of an area dragged out on it · **Date:** 2026-12-05 · **Supersedes:** the protocol check in [ADR 11](0011-linux-draws-through-one-x11-overlay.md)

## Context

[ADR 11](0011-linux-draws-through-one-x11-overlay.md) lets the GNOME Shell extension draw a take only when it runs in the exact protocol version screenyap speaks.
GNOME Shell loads an updated extension only at the next login, so every protocol bump, such as the one the [hide key](0023-a-key-hides-everything-screenyap-draws.md) brought, sent takes back to the X11 overlay until then.
On Wayland that overlay cannot draw over native Wayland windows such as most browsers, and it fell back with no word to the user.

## Decision

- A take uses the running extension from the oldest protocol version whose methods can draw it, which is 2. A feature a newer version added, such as the hide in 3, fails with an error that says to log in again, which the user sees as a notification.
- When the extension is installed but cannot draw a take, because it does not run or runs a copy too old to draw, the take still draws through the X11 overlay, and screenyap logs a warning for each such take and shows one notification per daemon that names the cause and the fix.
- Without the extension, outside GNOME, the X11 overlay is the design, and nothing is said.

## Consequences

An update that changes no existing method no longer costs drawing over Wayland windows until the next login.
A change to an existing method's arguments or meaning does not bump the protocol: it goes into a new D-Bus interface name, so a daemon of any version never calls a method whose shape it does not know.
