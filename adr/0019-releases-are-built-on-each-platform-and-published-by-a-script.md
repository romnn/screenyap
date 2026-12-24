# 19. Releases are built on each platform and published by a script

**Status:** accepted; its reason for staying off crates.io amended by [ADR 33](0033-the-built-in-engine-runs-whisper-cpp-itself-with-the-configured-language-and-vocabulary.md), which drops `clipy-local-stt`; amended by [ADR 48](0048-the-linux-binary-contains-its-gstreamer.md), which links GStreamer statically on Linux, and by [ADR 50](0050-the-linux-binary-is-compiled-on-the-oldest-system-it-runs-on.md), which compiles the Linux binary in an older system than its runner · **Date:** 2026-12-04

## Context

[ADR 9](0009-ship-a-single-cli-binary-per-platform.md) builds each release binary natively, because the Linux binary links the system's GStreamer and the macOS binary links Apple's frameworks and Metal.
GoReleaser cross-compiles from one Linux machine, and only its paid edition imports binaries built elsewhere, so it can neither build screenyap nor package binaries built on other runners.

## Decision

- `.github/workflows/binaries.yaml` builds `screenyap` on `ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-latest` and `macos-15-intel` through `task package`, which packs each binary with the license and the README into `screenyap_<version>_<os>_<arch>.tar.gz`.
  `build.yaml` runs it on every push to `main` and every pull request, so a change that breaks a release build fails there.
- On a tag, `release.yaml` runs the tests, then the same builds, then `task release`, which publishes the archives and their checksums as the tag's GitHub release and writes `Casks/screenyap.rb` in `romnn/homebrew-tap`.
- The release binaries build whisper.cpp with `GGML_NATIVE=OFF`, so they target a fixed CPU baseline (AVX2 on x86-64) rather than the runner's CPU, which a user's CPU may lack.
- The cask follows the casks GoReleaser writes for the other tools in the tap: the same archive names, the quarantine removal on macOS, and one archive per platform.
  On Linux it names the GStreamer packages screenyap needs at runtime and the glibc it needs.
- `task release` can run again for the same tag: it completes a release left half done, and never points the cask back at an older version.
- The crate is not published to crates.io: it depends on `clipy-local-stt` from git, which crates.io does not accept.

## Consequences

`scripts/release.sh` owns what GoReleaser would: the archive set, the checksums and the cask.
A new platform needs a runner in `binaries.yaml` and an entry in the script's platform list and cask.
The Linux binaries need the glibc of Ubuntu 24.04 or newer and the system's GStreamer, and the x86-64 binaries a CPU with AVX2.
