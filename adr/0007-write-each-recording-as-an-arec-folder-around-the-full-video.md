# 7. Each recording is an AREC folder around the full video

**Status:** accepted; where a take is until it is finished amended by [ADR 60](0060-a-take-is-made-in-screenyaps-own-folder.md); the frames amended by [ADR 32](0032-each-drawing-gets-a-strip-of-the-frames-around-it.md), which adds a frame strip for each drawing, and [ADR 34](0034-a-moment-is-framed-around-its-drawing.md), which adds a crop around it; the key moments amended by [ADR 39](0039-a-recording-logs-clicks.md), which adds clicks; the image format amended by [ADR 41](0041-frames-are-jpeg-except-the-crops.md), which saves the stills as JPEG; the key moments also amended by [ADR 43](0043-the-pen-strokes-of-one-gesture-are-one-moment.md), which makes the pen strokes of one gesture one moment · **Date:** 2026-12-04

## Context

Claude Code and Codex read text and images but not video, so a recording needs a text entry point that points at still frames.
The video must still be there, because an agent investigating a transition glitch or a layout shift has to extract frames between the marked moments.
[AREC 1.4](https://arecformat.org/spec) is an open (CC0) Markdown format for exactly this reader.
It already separates the time of an event from the time of the frame shown for it, says when processing was partial, lists what was not captured, and has a strict validator.
Unknown fields in its key moments are kept, so drawings can carry what the spec does not define.

## Decision

Each recording is a folder named after its start time, for example `~/Videos/screenyap/2026-12-04_14-03-22/`, holding exactly:

- `recording.mp4`, the full video with the microphone, always kept;
- `recording.arec`, an AREC 1.4 document of the recording profile;
- `frames/`, one PNG for each drawing.

`recording.arec` has one key moment per finished drawing, with source `draw`.
Its `t_ms` is when the drawing was finished, and its `frame_at_ms` is the time of a frame captured just after that which actually shows it.
Its `x` and `y` are the center of the drawing, and the moment also carries `tool`, `started_ms` and `bbox`, normalized to the frame like `x` and `y`.
Its caption quotes what was said while the drawing was made.
Erasing and clearing are not moments; the frames show their effect.

All times are positions in `recording.mp4`, so seeking the video to a moment's time shows that moment.
The transcript section quotes every segment with its time.
The document's instructions tell the agent how to extract any frame or frame range from the video with ffmpeg.

The folder's path goes to the clipboard only after `recording.arec` is written.
If transcription fails, the document says Partial and lists the gap, and the video and frames stay usable.

## Consequences

Any AREC reader, including Clipy's tools, can read a screenyap recording.
CI runs the official validator in strict mode on every recording it makes.

## References

- [AREC 1.4 specification](https://arecformat.org/spec)
- [ADR 8](0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md) for the transcript.
