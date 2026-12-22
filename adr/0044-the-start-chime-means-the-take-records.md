# 44. The start chime means the take records

**Status:** accepted · **Date:** 2026-12-22 · **Amends:** when the start chime plays in [ADR 21](0021-a-chime-marks-a-recordings-start-and-stop.md), and when a take counts as started in [ADR 37](0037-linux-encodes-on-an-nvidia-gpu-when-it-can.md)

## Context

[ADR 21](0021-a-chime-marks-a-recordings-start-and-stop.md) played the start chime before the capture started, so the microphone would not hear it, and accepted that a capture that then failed had chimed all the same.
On a machine without the GStreamer plugin that has `h264parse`, screenyap said it was ready, and each press chimed and then failed, so the user talked to a recording that did not exist.
A list of the elements to check for stood beside the pipeline's description, and `h264parse` was only in the description.

## Decision

- The start chime plays last, once the file has taken its first write, which needs video and sound from both encoders, and the overlay is up.
  The take cuts the chime out as it cuts a hidden stretch ([ADR 23](0023-a-key-hides-everything-screenyap-draws.md), [ADR 40](0040-macos-cuts-the-hidden-stretch-too.md)), on both platforms, and drawing starts after it, so no stroke falls into the cut.
- On Linux, screenyap builds the capture's own pipeline when it starts, without running it, and exits with what GStreamer lacks and the packages to install, so it says it is ready only when it has everything a recording needs.
- The capture passes the encoder's H.264 straight to `mp4mux`, without `h264parse`: both encoders put out the form `mp4mux` takes.
  Sound is always encoded with `avenc_aac`, from the package that also reads the video's frames back.
  Only the NVIDIA encoder still comes from `gstreamer1.0-plugins-bad`.

## Consequences

The video starts with the moment before the chime, a fraction of a second, and then jumps over it.
What is said while the chime plays is not recorded, as before.
The recording pill counts the chime's third of a second, which the video does not have.
The microphone is open while the chime plays; the output's latency and the room's echo can still reach the recording just after the cut, as before.
A plugin removed while screenyap runs shows only at the next take, which fails without a chime.
