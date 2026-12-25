# 11. Linux draws through an X11 overlay, natively or through XWayland, and GNOME can upgrade to the extension

**Status:** accepted; how X11 sessions take the pointer amended by [ADR 46](0046-the-x-server-gives-the-overlay-the-presses-made-with-a-tool-chord.md), and who draws under Wayland by [ADR 54](0054-the-overlay-uses-the-layer-shell-where-the-compositor-offers-it.md) · **Date:** 2026-12-04 · **Supersedes:** the Linux part of [ADR 3](0003-each-platform-gets-its-own-small-native-overlay.md) · **Amends:** [ADR 10](0010-ci-records-real-drawings-end-to-end-on-every-platform.md)

## Context

[ADR 3](0003-each-platform-gets-its-own-small-native-overlay.md) drew on GNOME only through a GNOME Shell extension.
GNOME Shell loads a newly installed extension only at the next login, unless it comes from extensions.gnome.org, so screenyap could not draw right after it was installed, and users had to log out first.

Spikes in a headless GNOME Shell 50.1 measured what Mutter does with XWayland override-redirect windows under a pointer that does not move:

- Changing a window's X Shape input region takes effect only at the next pointer motion, in both directions.
- Mapping a new window under the pointer takes the next press within about 10 ms, and unmapping it returns the next click to the app below just as fast.
- The app keeps its keyboard focus throughout, and a drag on the mapped window arrives as a drag.
- An `InputOnly` window has no Wayland surface and never receives the pointer.
- XWayland 24.1 crashes when a 32-bit window is mapped within about 0.3 seconds of its on-demand start.

The extension still has advantages worth comparing in daily use: its ink is drawn by the compositor itself, and it can name the focused window.

## Decision

On Linux an X11 overlay draws by default: an X11 client that runs natively under X11 and through XWayland under GNOME, KDE Plasma, Sway, Hyprland and other Wayland compositors.
It has two override-redirect windows with a 32-bit ARGB visual, reaching one pixel past every edge of the X screen, because Mutter treats a window exactly the size of a monitor as fullscreen and GNOME Shell then hides its top bar:

- **The ink window** shows the drawings for the whole recording, with an empty input region, so it never takes input.
- **The catch window** is fully transparent and mapped only while a drawing chord is held; mapping it makes the next press the overlay's, and unmapping it hands the pointer back.

The overlay never takes keyboard focus, so every key still reaches the focused app.
It connects when the daemon starts and maps nothing during its first second, which keeps clear of the XWayland startup crash.
Its coordinates are X screen pixels; the capture finds the portal's monitor among the X screen's monitors, which show the compositor's logical layout scaled by one factor, and the ink is sized by that factor.
The overlay also owns the clipboard selection, which XWayland passes on to Wayland apps, whichever overlay draws.

On GNOME the GNOME Shell extension is an optional upgrade:

- When GNOME Shell runs the extension in the protocol version screenyap speaks at the start of a take, the extension draws that take and names the focused window; its coordinates are the compositor's logical ones, which the portal uses too. Enabling or disabling the extension therefore takes effect with the next take.
- When the extension is not installed at all, screenyap installs and enables it, so GNOME Shell loads it at the next login, whenever that is; until then the X11 overlay draws.
- An installed copy that differs from the embedded one is rewritten for the next login, running or not, but one the user disabled stays disabled, which is how to switch back to the X11 overlay.

The Rust side of the extension lives in its own module, and the extension's JavaScript next to it, so nothing else depends on it.

## Consequences

screenyap draws immediately after installation on every Linux desktop with X11 or XWayland, without a logout.
A Wayland desktop without XWayland is not supported.
Ink drawn through XWayland is as sharp as the compositor scales X clients; GNOME 50 gives them native resolution.
The pointer leaves the app while a chord is held, so a hover state in the app ends when drawing starts.
A click within about 10 to 20 ms of pressing a drawing chord still reaches the app: the key arrives through evdev and the click through the compositor, and the catch window is mapped in between.
If the overlay's X connection fails, the daemon finishes the take and exits, since it can then neither draw nor hold the clipboard.
Two overlays draw on GNOME, so CI's GNOME job records once with the stock shell and once with the extension enabled ([ADR 10](0010-ci-records-real-drawings-end-to-end-on-every-platform.md)).
The extension keeps its known limits: its stage grab holds keys while a chord is down, a drag continues until its button is released, and its drawings arrive as D-Bus signals, so one finished at the very moment of the stop can miss the recording.
Keys are still read with evdev, which needs the `input` group ([ADR 4](0004-read-global-keys-from-evdev-on-linux-and-an-event-tap-on-macos.md)).

## References

- GNOME Shell's `extensionSystem.js`, which discovers extensions only at startup and through the extensions.gnome.org installer.
- [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md) for how window recordings choose their area.
