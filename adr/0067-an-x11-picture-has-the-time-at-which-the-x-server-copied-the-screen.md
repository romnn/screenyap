# 67. An X11 picture has the time at which the X server copied the screen

**Status:** accepted · **Date:** 2027-01-02 · **Amends:** a frame's time in [ADR 45](0045-x11-frames-are-shrunk-by-the-x-server-before-they-are-copied.md)

## Context

A picture had the time at which the X server was asked for it.
A busy X server serves the request later, and the picture shows the screen of that moment: it is ahead of its time by as long as the request waited.
In one CI run nearly every picture of a smooth video was two frames ahead ([#167](https://github.com/romnn/screenyap/issues/167)).
With requests that wait 15 ms, 3 of 5 recordings on a virtual desktop were like that.

## Decision

- Each request for a picture also asks for the X server's time, right before the copy of the screen.
  The server takes the requests of a connection in order, so that is when it copies the screen, and it costs no further round trip.
- The time comes from the `SERVERTIME` counter of the SYNC extension.
  Xorg and Xvfb count it on the monotonic clock in milliseconds, which is also the clock of the pipeline and of overlay events.
- It is kept between the time at which the picture was asked for and the time at which it was there, so a server with another clock can put a picture no further off than that.
- With its exact time, a picture in a cut is left out where those of every other source are, at the gate of the pipeline.

## Consequences

A picture's time can lag by up to two milliseconds, as the server counts whole ones and may read a coarser clock.
The X server must offer the SYNC extension too, as Xorg and Xvfb do.
