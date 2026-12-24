# 50. The Linux binary is compiled on the oldest system it runs on

**Status:** accepted · **Date:** 2026-12-24 · **Amends:** where the Linux binary is built in [ADR 19](0019-releases-are-built-on-each-platform-and-published-by-a-script.md), and the build of its GStreamer in [ADR 48](0048-the-linux-binary-contains-its-gstreamer.md)

## Context

A program needs at least the glibc it was built with, and starts only where its shared libraries have every function it calls.
The Linux binary took both from the machines that built it: its GStreamer from an Ubuntu 24.04 image, the rest from the runner.
So it did not start on Ubuntu 22.04 or Debian 12, and a newer runner would have ruled out more systems unnoticed ([#108](https://github.com/romnn/screenyap/issues/108)).

## Decision

- The first stage of `gstreamer/Dockerfile` names the oldest system the binary runs on, Ubuntu 22.04, and everything in the binary is compiled there.
- `task package` runs Cargo in that image, with the machine's Rust toolchain, whose own programs run on far older systems.
  Then it starts the binary there, with that system's libraries.
- `libpulse` and `libpipewire`, which the binary loads from the user's system, count as that system's too.
  Calling a function its versions lack fails the link, since the stand-ins have only theirs.
  Reading a field they lack fails to compile, since PipeWire's plugin is compiled with their headers; with newer ones it took a frame's time from beyond the end of the older library's struct.
- PipeWire's GStreamer plugin is that of 1.0.3, the newest that Ubuntu 22.04's `libpipewire` 0.3.48 can run.
  It carries one patch, which gives every frame its time as it arrives.
  The plugin used the compositor's times and had GStreamer hold each frame back by the delay of the first one, so a busy start slowed the whole recording, and one under GNOME 42, whose frames have no time, stood still after its first frame.
- The plugin copies each frame at once (`always-copy`), so only the source holds PipeWire's buffers.
  Handed on without a copy, a frame went back to PipeWire from whichever thread dropped it last, which could deadlock with the source and leave a recording that neither went on nor ended.

## Consequences

The binary runs with glibc 2.35 and libstdc++ 12, so on Ubuntu 22.04, Debian 12 and anything newer.
Raising that floor is a change of one line, and of the README and the cask that name it.
The copy costs nothing measurable at 1080p; at 4K the source delivers about a quarter fewer pictures on a busy machine.
Packaging on Linux needs Docker, and takes a minute longer in CI, which installs the compilers into the image anew.
A build with Cargo alone still works, and runs on systems as new as the one it was built on.
