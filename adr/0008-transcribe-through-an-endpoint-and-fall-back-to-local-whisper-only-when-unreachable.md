# 8. Transcription goes to an endpoint and falls back to local Whisper only when it is unreachable

**Status:** accepted; the fallback superseded by [ADR 30](0030-a-failing-endpoint-is-asked-again-then-the-built-in-engine-transcribes.md), which also falls back when the endpoint fails; the built-in engine amended by [ADR 31](0031-the-built-in-engine-hears-only-the-speech-at-a-normal-level.md), which gives it only the speech, and superseded by [ADR 33](0033-the-built-in-engine-runs-whisper-cpp-itself-with-the-configured-language-and-vocabulary.md), which runs whisper.cpp itself, and the upload amended by [ADR 42](0042-both-engines-hear-only-the-speech-in-slices-under-one-window.md), which sends only the speech, in slices of at most 28 s · **Date:** 2026-12-04

## Context

The user's Airtype desktop app serves an OpenAI-compatible transcription endpoint at `http://127.0.0.1:28282/v1` and schedules all local models within the GPU's memory.
A second Whisper loaded by screenyap beside it would compete for that memory.
Airtype accepts `model=whisper-1`, WAV or WebM uploads up to 100 MB, and `verbose_json` with segment timestamps only.
A 16 kHz mono WAV passes 100 MB after about 52 minutes.

## Decision

After a recording stops, screenyap decodes the microphone track of the finished `recording.mp4` to 16 kHz mono, so the speech shares the video's timeline.
It posts the audio to `{endpoint}/audio/transcriptions` with `response_format=verbose_json` and `timestamp_granularities[]=segment`, as WAV chunks of at most 30 minutes, and shifts each chunk's segments by its offset.

It falls back to a built-in whisper.cpp only when the endpoint cannot be reached: the connection is refused, the host is unknown or the connection times out.
screenyap checks this with a plain TCP connection to the endpoint's host and port before uploading, and reaches the endpoint without a proxy, so the check and the upload take the same route; once a connection is made, any failure is the endpoint's own.
An endpoint that answers with an error, or accepts the upload and then times out, is alive, so screenyap reports the failure in the document instead of starting a second inference outside Airtype's scheduler.

The built-in engine is Clipy's `clipy-local-stt` crate, pinned to a commit, with its `whisper` feature only (plus `metal` on macOS).
Its model, `whisper-small`, is downloaded with a pinned checksum the first time it is needed.

Configuration in `config.toml`: `endpoint`, `model`, `api_key_env` and `local_model`.

## Consequences

The built-in engine is the default `local-whisper` cargo feature; a build without it reports the transcript as failed when the endpoint is unreachable.
With Airtype running, screenyap never loads a model of its own.
The first offline recording waits for a one-time model download.

## References

- `clipy-local-stt` in [Clipy](https://github.com/clipy-recorder/clipy) (Apache-2.0), credited in `NOTICE`.
