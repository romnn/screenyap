# 59. A click does not cancel choosing the area

**Status:** accepted · **Date:** 2026-12-28 · **Amends:** how a selection is cancelled in [ADR 12](0012-window-recordings-record-the-focused-window-or-a-dragged-area.md)

## Context

While the user chooses the area of a window recording, ADR 12 lets a click without a drag cancel.
It did so silently, which read as "window recording does not work" ([#29](https://github.com/romnn/screenyap/pull/29)).

## Decision

A click, or a drag of fewer than 8 points in either direction, chooses nothing, and the selection waits for the next drag.
A right-click cancels, and so does the window key.

## Consequences

This holds on every platform; macOS followed Linux only with [#158](https://github.com/romnn/screenyap/issues/158).
