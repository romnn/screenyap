# 44. The start chime means the take records

**Status:** accepted · **Date:** 2026-12-22 · **Amends:** when the start chime plays in [ADR 21](0021-a-chime-marks-a-recordings-start-and-stop.md)

## Context

[ADR 21](0021-a-chime-marks-a-recordings-start-and-stop.md) played the start chime before the capture started, so the microphone would not hear it, and accepted that a capture that then failed had chimed all the same.
On a machine without the GStreamer plugin that has `h264parse`, screenyap said it was ready, and each press chimed and then failed, so the user talked to a recording that did not exist.
A list of the elements to check for stood beside the pipeline's description, and `h264parse` was only in the description.

## Decision

- The start chime plays last, once the capture has started, with sound heard and video encoded, and the overlay is up.
  A capture that has ended by then does not chime.
- The take records on while the chime plays, on both platforms, with the microphone's samples from that time replaced by silence.
  Nothing is cut, so the video, the pill, the drawings and the clicks keep their times, drawing works from the start, and a stop never waits for the chime.
- On Linux, screenyap builds the capture's own pipeline when it starts, without running it, and exits with what GStreamer lacks and the packages to install, so it says it is ready only when it has everything a recording needs.
- The capture passes the encoder's H.264 straight to `mp4mux`, without `h264parse`: both encoders put out the form `mp4mux` takes.
  Sound is always encoded with `avenc_aac`, from the package that also reads the video's frames back.
  Only the NVIDIA encoder still comes from `gstreamer1.0-plugins-bad`.

## Consequences

The video starts a moment before the chime.
What is said while the audio output opens and the chime plays is not recorded, as before.
The output's latency and the room's echo can still reach the recording just after the silence, as before.
Cutting the chime out instead, as a hidden stretch is cut, was tried first: it spliced the start of every take, so a frame or a drawing near the splice could land at the wrong time.
On macOS a whole microphone buffer that reaches into the chime is silenced, a few milliseconds more at each end.
A disk that is full or fills up can still fail a take after its chime; screenyap then ends the take and says so.
A plugin removed while screenyap runs shows only at the next take, which fails without a chime.
