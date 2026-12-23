# 9. screenyap ships as a single CLI binary per platform

**Status:** accepted, amended by [ADR 19](0019-releases-are-built-on-each-platform-and-published-by-a-script.md), which publishes the Linux binaries through the Homebrew tap too, and amended by [ADR 48](0048-the-linux-binary-contains-its-gstreamer.md), which links GStreamer statically on Linux · **Date:** 2026-12-04

## Context

The tool is a daemon with no windows of its own, so an app bundle, a disk image or an installer would only add packaging.
A command-line binary on macOS can still show an `NSPanel`, use ScreenCaptureKit and install an event tap.

## Decision

There is one binary, `screenyap`, and nothing else to install.

- **macOS:** installed with Homebrew from a tap, with no `.app` or `.dmg`.
  The binary embeds an `Info.plist` in its `__TEXT,__info_plist` section, so macOS shows the microphone usage description.
  Screen Recording, Microphone and Input Monitoring are granted to whatever runs it: the terminal, or the launch agent.
- **Linux:** a glibc binary that links the system's GStreamer, distributed as a release archive and through `cargo install`.
  The GNOME Shell extension is embedded and installed by the binary itself.

Release binaries are built natively on each platform rather than cross-compiled, because the Linux binary links GStreamer and the macOS binary links Apple frameworks.

## Consequences

There is no musl or fully static Linux build.
On macOS, permissions granted to an ad-hoc signed binary may have to be granted again after an upgrade.

## References

- [ADR 6](0006-capture-with-the-portal-and-gstreamer-on-linux-and-screencapturekit-on-macos.md)
