# 51. Removing ink ends a pen gesture

**Status:** accepted · **Date:** 2026-12-25 · **Amends:** which pen strokes are one gesture in [ADR 43](0043-the-pen-strokes-of-one-gesture-are-one-moment.md)

## Context

A pen stroke joined the drawing before it by time and place alone, also when the user had just cleared or erased that drawing ([#121](https://github.com/romnn/screenyap/issues/121)).
Someone who clears a stroke that went wrong and draws it again does exactly that.
A gesture's still is a frame that shows each of its strokes, so such a drawing got no still, and its moment covered ink the user had taken back.

## Decision

Clearing the ink, or erasing any drawing, ends the gesture: the next stroke begins a drawing of its own.
The overlay owns the ink, so it says with each finished drawing whether ink was removed since the one before.
It does not matter which drawing was erased, since someone who reaches for the eraser between two strokes is no longer drawing one gesture.

## Consequences

The drawing the user removed keeps its moment, with the still found while it showed.
An extension from before the update, which GNOME Shell runs until the next login, does not say it, and its strokes join as before.
