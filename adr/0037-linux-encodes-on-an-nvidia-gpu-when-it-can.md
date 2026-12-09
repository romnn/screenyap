# 37. Linux encodes on an NVIDIA GPU when it can

**Status:** accepted · **Date:** 2026-12-09 · **Amends:** the encoder in [ADR 20](0020-linux-encodes-at-constant-quality-without-a-rate-cap.md)

## Context

Every frame passes through the H.264 encoder before it reaches the disk, since raw frames at 2560×1440 and 60 frames per second come to about 880 MB/s.
`x264enc` runs on the CPU, and on a busy machine it fell behind: the video lost seconds and every drawing's still was missed ([#65](https://github.com/romnn/screenyap/issues/65)).
[#70](https://github.com/romnn/screenyap/pull/70) made a slow encoder drop frames instead of stalling the capture, which keeps the timeline, but the video still loses frames whenever the encoder cannot keep up.

Encoding 60 seconds of a real 2560×1440 recording, each encoder fed by the same decoder:

| Encoder | CPU for the encoder | Size | PSNR |
| --- | --- | --- | --- |
| `x264enc`, quantizer 20, `veryfast` | about 40 s | 9.9 MB | 57.1 dB |
| `nvautogpuh264enc`, QP 20, from `BGRx` | about 6 s | 10.6 MB | 42.6 dB |
| `nvautogpuh264enc`, QP 20, from `NV12` | about 2.5 s | 10.9 MB | 53.1 dB |

The text in a crop of the same frame reads the same in all but the second.

## Decision

On Linux the capture encodes with NVIDIA's `nvautogpuh264enc` when it works on the machine, and with `x264enc` as [ADR 20](0020-linux-encodes-at-constant-quality-without-a-rate-cap.md) describes otherwise.

- It encodes at constant quality, QP 20, without a rate cap, from `NV12` made by `videoconvert`, with no B-frames and a keyframe every 10 seconds.
- Whether it works is found once per daemon, by encoding two small frames: the plugin, in `gstreamer1.0-plugins-bad`, can be installed where no GPU, driver or free encoding session lets it encode.
  The daemon logs which encoder it chose.

## Consequences

On a machine with an NVIDIA GPU, recording takes a fraction of the CPU, so other load no longer makes the encoder drop frames.
Its video is slightly less faithful than `x264enc`'s at the same size, which does not show in text.
Intel and AMD GPUs are not used; their encoders need GStreamer plugins the supported systems do not install by default.
An encoding session the GPU loses during a take fails the capture as any encoder error does; the video plays up to its last fragment.
