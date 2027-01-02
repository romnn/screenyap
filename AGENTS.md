# screenyap

screenyap records the screen, the microphone and on-screen drawings into one folder a coding agent can read.
[PLAN.md](PLAN.md) gives the overview and the milestones.

## The first rule

Whatever the user recorded is on disk and plays, whatever else fails: a crash, a kill, a stop that never finishes, lost audio or a missing still makes a take partial, never lost ([ADR 28](adr/0028-a-recording-is-never-lost.md)).
A design whose durability depends on a clean finish, that tears down recorded data on a timer, or that keeps part of a take only in memory breaks this rule.

## Architecture decisions

Lasting design decisions are recorded in [`adr/`](adr/).
Read the ADRs that govern an area before changing it.
A change that alters a recorded decision adds a new ADR that supersedes the old one, rather than editing the old decision.

Scope is deliberately small: [ADR 1](adr/0001-record-talk-and-draw-feedback-into-one-folder-for-agents.md) lists what screenyap does and what it leaves out.
A feature outside that list needs a new ADR first.

## Task runner

Everything runs through [Task](https://taskfile.dev) (`taskfile.yaml`); run a `task …` command exactly as written.

| Task | Purpose |
| --- | --- |
| `task check` | type-check the host target |
| `task test` | unit tests (nextest, `default` profile) |
| `task test:integration` | end-to-end tests that record a real desktop session |
| `task test:integration:sway` | end-to-end tests that record whole takes in a headless Sway |
| `task test:integration:gnome` | the same tests in a headless GNOME, with the extension |
| `task test:integration:takes` | the same tests in the desktop they are started in, as on a Mac |
| `task lint:fc` | the lint gate: clippy on Linux and macOS targets, then ast-grep |
| `task format` | `cargo fmt --all` |
| `task typos` | spellcheck |
| `task build:gstreamer` | build the static GStreamer the Linux binary contains, with Docker |
| `task package` | build the release binary for this machine and pack it into `dist/` |
| `task release` | publish `dist/` as the tag's GitHub release and update the Homebrew cask (CI only) |

`task lint:fc` and `task test` are the gates; "done" means green there.
CI runs them in `.github/workflows/`: `test` on Linux and macOS, `lint` on Linux, and `build`, which builds the release binaries on every platform ([ADR 19](adr/0019-releases-are-built-on-each-platform-and-published-by-a-script.md)).
From Linux, `task lint:fc` checks the macOS target through cargo-zigbuild without the default `local-whisper` feature, whose Metal build needs Apple's SDK; macOS checks its own target in full, and Linux only natively.

On Linux the binary contains a static GStreamer ([ADR 48](adr/0048-the-linux-binary-contains-its-gstreamer.md)), so run `task build:gstreamer` once, and again when `gstreamer/` changes; it needs Docker.

To profile, build with `--features trace` and run with `--trace-output <FILE>`, which writes a Perfetto trace of screenyap's spans; release builds never carry the feature.
Stop a traced daemon with one Ctrl-C or SIGTERM, which finishes the trace; a second one ends the process before it can.

## Tests

Unit tests are fast and hermetic and run in the `default` nextest profile.
End-to-end tests drive a real session with injected input and live in modules named `integration_tests`, which only the `integration` and `ci` profiles run ([ADR 10](adr/0010-ci-records-real-drawings-end-to-end-on-every-platform.md)).
An end-to-end test that cannot capture, inject input or draw fails; it never skips.
Whole takes (`crates/screenyap/tests/takes/`) run the real binary with a keyboard and a mouse of their own, in a headless desktop that `scripts/headless-desktop.sh` starts, or on macOS in the one of whoever is logged in.
Every program on the machine that reads keyboards gets what they type, also outside that desktop, so they run only with `SCREENYAP_TEST_KEYBOARD=1`, which belongs on a machine nobody works on, such as a CI runner or a virtual machine.

## Code map

The binary's crate is `crates/screenyap`; each module owns one part of the workflow.

| Module | Owns |
| --- | --- |
| `keys/` | the key model, chord parsing (`chord.rs`), and the tracker that turns key events into actions (`tracker.rs`) |
| `drawing/` | tools, shapes and the ink style; `stroke.rs` is a stroke's geometry and what a finished drawing reports, shared by the overlays; `pill.rs` is the recording pill's measures, colors and time, shared by those written in Rust |
| `geometry.rs`, `video.rs`, `clock.rs` | desktop coordinates; video frames, sizes and the desktop-to-video mapping; the monotonic clock events and frames share |
| `recording/` | one take, from start to delivery; `stills.rs` finds and saves each drawing's still, `strips.rs` the frame strip around it, `workplace.rs` where takes are made and how a finished one reaches the user's folder, and `room.rs` what all of it leaves free on the disk |
| `arec/` | the AREC document |
| `transcribe/` | the transcript, the endpoint client, the local fallback and audio decoding |
| `daemon.rs`, `quit.rs`, `config.rs`, `main.rs` | the event loop and the states of a take, the signals that end it, the configuration file, and wiring |
| `chime.rs` | the start and stop chimes, as WAV files each platform's `sound.rs` plays, and the one player that keeps them in order |
| `platform/` | everything that differs per platform, behind one API (`platform/mod.rs`), and the rules both backends share: the capture's timeline (`timing.rs`) and which monitor a recording covers (`placement.rs`) |
| `platform/linux/input/` | the keyboard reader (`mod.rs`) and how `screenyap setup` grants it the keyboards, through a udev rule or the `input` group (`access.rs`) |
| `platform/linux/frames.rs` | frames read back from a finished video, through GStreamer |
| `platform/linux/capture/` | the ScreenCast portal (`portal.rs`), the X server's screen (`x11.rs`), the GStreamer pipeline (`pipeline.rs`) and the crop (`crop.rs`) |
| `platform/linux/overlays.rs` | whoever draws in this session, behind one API: the layer shell's overlay, the X11 overlay or the GNOME Shell extension |
| `platform/linux/sketch/` | what the two overlays written in Rust show, and what has to be painted again (`mod.rs`): the ink (`ink.rs`) and the recording pill (`pill.rs`) |
| `platform/linux/wayland/` | the overlay on compositors with the layer shell: its API, connection and clipboard (`mod.rs`), pointer and modes (`state.rs`), and one monitor's surface and painting (`monitor.rs`) |
| `platform/linux/x11/` | the X11 overlay: its API (`mod.rs`), X resources (`setup.rs`), pointer and modes (`state.rs`), the presses the X server hands over (`chords.rs`), the clicks it delivers to the apps (`clicks.rs`), painting (`paint.rs`), the clipboard (`clipboard.rs`), and what the X server says about the desktop (`desktop.rs`) |
| `platform/linux/gnome_shell/` | the optional GNOME Shell extension: the D-Bus client (`mod.rs`), installing it (`install.rs`), and its JavaScript (`extension/`) |
| `platform/macos/` | AppKit on the main thread (`app.rs`), the event tap (`input.rs`), the overlay panel (`overlay.rs`), the recording pill's (`pill.rs`), ScreenCaptureKit into `AVAssetWriter` (`capture.rs`), frames read back from a finished video (`frames.rs`), the host clock (`clock.rs`), displays (`displays.rs`), the focused window (`window.rs`), and the clipboard and notifications (`system.rs`) |

## Platform code

Platform-specific code lives in per-platform modules selected once with `cfg_select!`, behind the same API on every platform.
Shared code contains no `#[cfg]` gates.

## Changelog

A pull request with a user-facing change (a feature, a fix users can notice, a behavior or breaking change) adds one bullet under `## Unreleased` in `CHANGELOG.md`: a bold one-line statement of what users notice, optionally followed by one short sentence naming the config key, command or flag.
Lead a breaking change with `**Breaking:**`.
CI, tooling, tests, refactors and dependency bumps get no entry.

## Releases

screenyap stays at `0.x`, so a release is a minor one exactly when `## Unreleased` holds a `**Breaking:**` entry, and a patch otherwise.
A patch keeps these surfaces stable:

- the command line and the default key bindings;
- `config.toml`: its keys and what each one means;
- the recording folder: its file names and the fields screenyap adds to AREC moments.
