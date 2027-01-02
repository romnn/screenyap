# 67. An X11 picture has the time at which the X server copied the screen

**Status:** accepted · **Date:** 2027-01-02 · **Amends:** a frame's time in [ADR 45](0045-x11-frames-are-shrunk-by-the-x-server-before-they-are-copied.md)

## Context

A picture had the time at which the X server was asked for it.
A busy X server serves the request later, and the picture shows the screen of that moment: it is ahead of its time by as long as the request waited.
In one CI run nearly every picture of a smooth video was two frames ahead ([#167](https://github.com/romnn/screenyap/issues/167)).

## Decision

- Each request for a picture also asks for the X server's time, right before the copy of the screen, and that is the picture's time.
  The server takes the requests of a connection in order, and it costs no further round trip.
- The time comes from the `SERVERTIME` counter of the SYNC extension, which counts the milliseconds of the monotonic clock, as the pipeline and overlay events do.
  Only its lowest 32 bits count: a server that starts after 49.7 days of uptime does not know the others.
- A picture in a cut is left out where those of every other source are, at the gate of the pipeline.

## Consequences

A picture's time is a few milliseconds early at most, as the server counts whole ones and may do something else between the two requests.
The X server must offer the SYNC extension too, as Xorg and Xvfb do.
