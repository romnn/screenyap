# 30. A failing endpoint is asked again, then the built-in engine transcribes

**Status:** accepted · **Date:** 2026-12-07 · **Supersedes:** the fallback in [ADR 8](0008-transcribe-through-an-endpoint-and-fall-back-to-local-whisper-only-when-unreachable.md)

## Context

ADR 8 let the built-in Whisper run only when nothing accepted a connection at the endpoint.
An endpoint that answered with an error, timed out, or returned no timestamps left the take without a transcript ([#55](https://github.com/romnn/screenyap/issues/55)).
The rule kept a second model away from the endpoint's GPU, but it cost the transcript exactly when the machine was busy.
A take without a transcript is a partial take, and [ADR 28](0028-a-recording-is-never-lost.md) asks screenyap to make partial takes rare.

## Decision

The transcript is atomic: the whole audio with correct times, or a failure.

screenyap asks the endpoint up to three times, waiting 2 s and then 4 s between attempts.
Each attempt sends every piece of audio, and any failure fails the attempt, including a connection that is refused and a reply with text but no timestamps.
An attempt the endpoint left unanswered for the whole 20-minute response timeout is not repeated; one whose connection timed out is.
When the endpoint has failed, the built-in engine transcribes the audio.
A result in which it skipped stretches it could not transcribe counts as a failure.
Only when the built-in engine fails too does the document say there is no transcript, giving both reasons.

The built-in engine skips every 0.4 s in which no sample reaches -30 dBFS as silence, and a quiet microphone records whole takes under that.
So screenyap raises the audio first, until the level that a thousandth of the samples above -60 dBFS exceed reaches -10 dBFS, and clips the few samples above it.
A take that stays under -60 dBFS there is left as it is.

screenyap no longer checks whether the endpoint is reachable before uploading.

## Consequences

The built-in engine can now run next to a live but failing endpoint and share its GPU.
A request that timed out may still be running on the endpoint while the built-in engine works.

A quiet microphone's room noise is raised along with its speech, so the built-in engine hears the whole take, as the endpoint does.

When no endpoint runs, transcription starts about 6 s later than before, after the two waits.

A build without the `local-whisper` feature still reports the transcript as failed once the endpoint has failed three times.
