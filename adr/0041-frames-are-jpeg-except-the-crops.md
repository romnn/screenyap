# 41. Frames are JPEG, except the crops

**Status:** accepted · **Date:** 2026-12-10 · **Amends:** the image format in [ADR 7](0007-write-each-recording-as-an-arec-folder-around-the-full-video.md), [ADR 32](0032-each-drawing-gets-a-strip-of-the-frames-around-it.md) and [ADR 35](0035-speech-away-from-drawings-gets-a-frame-of-the-screen.md)

## Context

Every image in `frames/` was a PNG, and the full-frame stills dominated a take's folder: a 4-minute take with 48 drawings had a 28.7 MB video and 77 MB of frames, 56 MB of it the 2560×1440 stills at about 1.2 MB each ([#81](https://github.com/romnn/screenyap/issues/81)).
A screen's text and flat colors compress well as JPEG at a high quality: the same still is 503 KB as a JPEG at quality 90 without chroma subsampling, against 1.27 MB as PNG, and a crop of it reads the same.
Encoding either takes a few tens of milliseconds on screenyap's blocking pool, so the format changes the disk, not the CPU.

## Decision

The full-frame stills, the frame strips and the frames of speech are JPEG at quality 90 with full color resolution, so thin red ink keeps its edges, named `.jpg`.
The crops around the drawings stay PNG: they are small, and they are what the agent reads text from first, so they stay exact.

## Consequences

A take's frames take about a third of the space they did.
The file names in `frames/` change from `.png` to `.jpg` for the stills, the strips and the frames of speech, which is a breaking change to the recording folder.
