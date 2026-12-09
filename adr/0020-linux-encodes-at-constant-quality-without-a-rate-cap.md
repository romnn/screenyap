# 20. Linux encodes at constant quality without a rate cap

**Status:** accepted; the encoder amended by [ADR 37](0037-linux-encodes-on-an-nvidia-gpu-when-it-can.md), which encodes on an NVIDIA GPU when it can · **Date:** 2026-12-04 · **Amends:** the Linux encoding in [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md)

## Context

[ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md) encodes with `x264enc` in constant-quality mode with a keyframe every second.
In that mode `x264enc` also caps the rate at its `bitrate` property, 2 Mbit/s unless set, so a 2560×1440 recording at 60 frames per second turned into blocks whenever the screen moved, and the blockiness pulsed with each keyframe.
A real 2-minute recording came out at 30 MB with text unreadable during scrolling.

Two lossless 14-second clips of a real page, encoded with each setting and scored against the source:

| Clip | Setting | MB per minute | PSNR |
| --- | --- | --- | --- |
| scrolling | quantizer 23, 2 Mbit/s cap, keyframe every second | 15.9 | 27.5 dB |
| scrolling | quantizer 20, no cap, default keyframe interval | 11.1 | 45.6 dB |
| still, small motion | quantizer 20, keyframe every second | 26.8 | 45.9 dB |
| still, small motion | quantizer 20, keyframe at most every 10 seconds | 5.2 | 45.4 dB |

## Decision

- `x264enc` keeps constant quality, at quantizer 20 instead of 23, with its rate cap switched off by `vbv-buf-capacity=0`.
  Raising `bitrate` instead would leave a cap that busy content can still reach, and makes x264 declare a higher H.264 level than small recordings need, which some players refuse.
- The keyframe interval is `x264enc`'s default: at most 10 seconds at 60 frames per second, sooner on a scene change.

## Consequences

Text stays sharp while the screen moves, and a mostly still recording takes a few MB per minute; 5.2 on the clip above.
The stills come from the frames before encoding, so they do not change.
Seeking to a frame decodes up to 10 seconds of video, which takes longer the slower the decoder.
