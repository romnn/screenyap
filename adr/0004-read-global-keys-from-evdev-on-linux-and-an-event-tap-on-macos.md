# 4. Global keys are read from evdev on Linux and from an event tap on macOS

**Status:** accepted; amended by [ADR 13](0013-screenyap-setup-grants-keyboard-access-through-a-udev-rule.md), which grants keyboard access without the `input` group · **Date:** 2026-12-04

## Context

Hold-to-draw needs both the press and the release of a key, including a modifier held alone, from anywhere on the desktop.
On Wayland an application sees no keys unless it has focus.

The GlobalShortcuts portal exists on GNOME 50, KDE and Hyprland, but it cannot bind a modifier alone, it needs a consent dialog, and its release events vary by compositor.
Mutter matches a release against the modifiers still held, so releasing Ctrl before the main key can lose it, and KDE has reported push-to-talk releases firing for the wrong key.

## Decision

- **Linux, Wayland and X11 alike:** read every keyboard under `/dev/input` with evdev, read-only and without grabbing, and pick up keyboards plugged in later.
  This needs membership in the `input` group, and the daemon says so when it is missing.
- **macOS:** a listen-only `CGEventTap` for key down, key up and `flagsChanged`, the last one being what a modifier held alone produces.
  This needs the Input Monitoring permission.

Neither swallows keys, which is why the default bindings in [ADR 2](0002-draw-only-while-a-key-chord-is-held.md) are harmless when apps see them.

## Consequences

One input path serves every Linux session, and CI can drive it with a virtual keyboard through uinput.
Users outside the `input` group must join it; the portal remains the alternative if that proves a barrier.

## References

- [Linux input event codes](https://docs.kernel.org/input/event-codes.html)
- [GlobalShortcuts portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html), [KDE bug 484525](https://bugs.kde.org/show_bug.cgi?id=484525)
