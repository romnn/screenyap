# 20. Linux encodes for sharp text, with a keyframe every 10 seconds

**Status:** accepted · **Date:** 2026-12-04 · **Amends:** the Linux encoding in [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md)

## Context

[ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md) encodes with `x264enc` in constant-quality mode with a keyframe every second.
In that mode `x264enc` also caps the rate at its `bitrate` property, 2 Mbit/s unless set, so a 2560×1440 recording at 60 frames per second turned into blocks whenever the screen moved, and the blockiness pulsed with each keyframe.
A real 2-minute recording came out at 30 MB with text unreadable during scrolling.

Encoding lossless clips of a real page with each setting, scored against the source:

| Clip | Setting | MB per minute | PSNR |
| --- | --- | --- | --- |
| scrolling | quantizer 23, 2 Mbit/s cap, keyframe every second | 15.9 | 27.5 dB |
| scrolling | quantizer 20, keyframe every 10 seconds | 11.1 | 45.6 dB |
| still, small motion | quantizer 20, keyframe every second | 26.8 | 45.9 dB |
| still, small motion | quantizer 20, keyframe every 10 seconds | 5.2 | 45.4 dB |

## Decision

- `x264enc` keeps constant quality, at quantizer 20 instead of 23, with its cap raised to 100 Mbit/s, which no screen reaches at that quality.
- A keyframe comes every 10 seconds instead of every second.

## Consequences

Text stays sharp while the screen moves, and a mostly still recording takes about 5 MB per minute.
The stills come from the frames before encoding, so they do not change.
Seeking to a frame decodes up to 10 seconds of video; with ffmpeg that takes about half a second.
