# 48. The Linux binary contains its GStreamer

**Status:** accepted; amended by [ADR 50](0050-the-linux-binary-is-compiled-on-the-oldest-system-it-runs-on.md), which builds it on the oldest system the binary runs on · **Date:** 2026-12-23 · **Supersedes:** the Linux binary's link to the system's GStreamer in [ADR 9](0009-ship-a-single-cli-binary-per-platform.md), and the runtime packages in [ADR 19](0019-releases-are-built-on-each-platform-and-published-by-a-script.md)

## Context

Whether screenyap recorded depended on which GStreamer packages a machine had and on their versions.
A missing `gstreamer1.0-plugins-bad` made every recording fail, and properties renamed in GStreamer 1.26 kept the GPU's encoder unused on Ubuntu 24.04 ([#95](https://github.com/romnn/screenyap/issues/95)).

## Decision

- The Linux binary is linked with a static GStreamer that has only the plugins screenyap uses, x264, and FFmpeg's AAC encoder and H.264 decoder.
  PipeWire's own GStreamer plugin is compiled in with them.
  It never looks for plugins on the system.
- `gstreamer/Dockerfile` builds it from pinned commits into `target/gstreamer`, for developers and CI alike.
  GStreamer's release decides the versions of GLib, FFmpeg and x264, so one pin moves them all.
- These stay on the system: glibc and the C and C++ runtimes; `libpulse` and `libpipewire`, which have to fit the services they talk to; and the NVIDIA driver, which is opened when it is there.
- x264 makes the binary GPL, version 3, while screenyap's source stays MIT.
  Each release carries the licenses in its archives and the complete source as `screenyap_<version>_source.tar.gz`.

## Consequences

- A machine needs `libpulse` and `libpipewire` for the program to start, in an X11 session too.
  Loading `libpipewire` only for Wayland would need a stand-in for each of its functions.
- `cargo install --git` cannot run the Docker step, so on Linux screenyap is installed from a release or built from a checkout.
- A fix in GStreamer or a codec reaches users only with a release of screenyap.
  The codecs see only what screenyap records and wrote itself.
- Without GStreamer's registry, NVIDIA's plugin asks every GPU what it can encode at each launch of the daemon, 1.8 s with two of them, and no longer at the first recording.
