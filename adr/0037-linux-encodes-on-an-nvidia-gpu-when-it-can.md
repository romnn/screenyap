# 37. Linux encodes on an NVIDIA GPU when it can

**Status:** accepted; when a take counts as started amended by [ADR 44](0044-the-start-chime-means-the-take-records.md) · **Date:** 2026-12-09 · **Amends:** the encoder in [ADR 20](0020-linux-encodes-at-constant-quality-without-a-rate-cap.md)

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

On Linux each take starts with NVIDIA's `nvautogpuh264enc` when its plugin, in `gstreamer1.0-plugins-bad`, is installed, and with `x264enc` as [ADR 20](0020-linux-encodes-at-constant-quality-without-a-rate-cap.md) describes otherwise.

- It encodes at constant quality, QP 20, without a rate cap, from `NV12` made by `videoconvert`, with no B-frames and a keyframe every 10 seconds.
- A take counts as started only once its encoder has put out a frame.
  When the start fails with the GPU's encoder, for want of a driver, a free encoding session or support for the take's size, the take starts again with `x264enc`, so the choice is tried with the take's own settings every time.
  The daemon logs which encoder each take started with.

## Consequences

On a machine with an NVIDIA GPU, recording takes a fraction of the CPU, so other load no longer makes the encoder drop frames.
Its video is slightly less faithful than `x264enc`'s at the same size, which does not show in text.
Intel and AMD GPUs are not used; their encoders need GStreamer plugins the supported systems do not install by default.
A failed start with the GPU's encoder delays that take's start by the time the failure takes to show.
An encoding session the GPU loses later in a take fails the capture as any encoder error does; the video plays up to its last fragment.
