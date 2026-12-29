# 63. A shared monitor is found again wherever it is

**Status:** accepted · **Date:** 2026-12-29 · **Amends:** how the token of a monitor is found in [ADR 52](0052-a-screen-recording-under-wayland-shows-the-monitor-in-use.md), and what is asked for with one monitor in [ADR 57](0057-the-layer-shell-says-which-monitor-is-in-use.md)

## Context

screenyap kept each monitor's restore token with the monitor's place on the desktop.
Docking a laptop, or moving, turning or scaling a monitor, changes that place, so the desktop asked again although it would still have honoured the token ([#156](https://github.com/romnn/screenyap/issues/156)).

The portals honour a token by the name of the output (Sway, Hyprland), by the maker, model and serial number of the monitor (GNOME), or by the monitor's upper left corner on the desktop (KDE Plasma, up to 6.8 at least).

## Decision

- screenyap keeps with each token what tells its monitor from the others, and finds it by that: the output's name on the layer shell, and on GNOME with the extension what its portal goes by, which Mutter says.
  Where two of GNOME's monitors say the same or nothing, their connectors tell them apart.
- Where nothing tells the monitors apart, and for tokens saved by an older version, the place decides as before.
- With one monitor, screenyap asks for that one instead of the one shared last, which may be unplugged.
- As before, a token that shares another monitor than the one wanted is given back, and the portal asks.
  What it shares then is recorded, since the user can pick another monitor on purpose.

## Consequences

On Sway, Hyprland and GNOME with the extension the desktop asks once for each monitor, however the monitors are arranged later, as long as it lets the portal remember.
KDE Plasma asks again for a monitor whose upper left corner has moved, and once for each of two that have swapped places.
On Sway and Hyprland a monitor on another connector is another monitor, for their portals as for screenyap.
GNOME's portal shares the first of several monitors that say the same, so it can ask again for the others.
