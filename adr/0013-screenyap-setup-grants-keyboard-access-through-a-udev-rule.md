# 13. `screenyap setup` grants keyboard access through a udev rule, without a logout

**Status:** accepted, amended by [ADR 18](0018-screenyap-setup-can-join-the-input-group-instead.md), which lets setup join the `input` group instead · **Date:** 2026-12-04 · **Amends:** [ADR 4](0004-read-global-keys-from-evdev-on-linux-and-an-event-tap-on-macos.md)

## Context

[ADR 4](0004-read-global-keys-from-evdev-on-linux-and-an-event-tap-on-macos.md) reads keys from `/dev/input`, which Linux opens only to root and the `input` group.
Joining the group takes effect at the next login, so a new user could not start a recording right after installing screenyap.
The GlobalShortcuts portal needs no permission, but it cannot bind a modifier held alone, which the drawing chords of [ADR 2](0002-draw-only-while-a-key-chord-is-held.md) are.

systemd-logind already gives the user at the active local seat access to devices tagged `uaccess`, such as sound cards and cameras, and applies it to running sessions when udev processes the device again.

## Decision

- `screenyap setup` installs `/etc/udev/rules.d/70-screenyap.rules` through `sudo`, which tags every keyboard for `uaccess`, then reloads the rules and triggers the keyboards, so the running session can read them at once.
  It explains what the rule grants before `sudo` asks for the password, runs `sudo`, `tee` and `udevadm` from the system's directories rather than the caller's `PATH`, and afterwards checks that a keyboard opens, as the daemon checks at its start.
- Before it changes anything, setup asks logind whether the caller is the user logged in at the computer, since that is who `uaccess` grants to; over SSH as another user it would grant someone else.
- The daemon opens keyboards read-only.
- The daemon names `screenyap setup` when it can open no keyboard.
- The `input` group keeps working, and remains the way for a session not at the active local seat, such as one over SSH.
- On macOS, `setup` will request the Input Monitoring permission, which the event tap needs.

## Consequences

A first install needs one password prompt and no logout.
Like the `input` group, the rule lets any program the user runs read the keyboards and write to them, which means typing as the user, which Wayland otherwise keeps from clients.
Deleting the file stops new grants, but access already granted lasts until the devices are processed again, so taking it back means deleting the file and restarting.
Unlike the group, it applies only to keyboards, and only to the user logged in at the computer, but to whoever that is at any time and to all of their processes, ones started over SSH included.
Someone else who takes over the computer while `sudo` waits for the password gets the access in place of the caller.

## References

- [systemd-logind and `uaccess`](https://www.freedesktop.org/software/systemd/man/latest/sd-login.html), [udev rules](https://www.freedesktop.org/software/systemd/man/latest/udev.html)
