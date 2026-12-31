<h1 align="center">screenyap</h1>

<p align="center">Talk and draw on your screen for a coding agent</p>

<p align="center">
    <a href="#install">Install</a> · <a href="#example">Example</a> · <a href="#keys">Keys</a> ·
    <a href="#configuration">Configuration</a>
</p>

<p align="center">
    <a href="https://github.com/romnn/screenyap/actions/workflows/build.yaml"
        ><img
            alt="build status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/screenyap/build.yaml?branch=main&label=build"
    /></a>
    <a href="https://github.com/romnn/screenyap/actions/workflows/test.yaml"
        ><img
            alt="test status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/screenyap/test.yaml?branch=main&label=test"
    /></a>
    <a href="https://deps.rs/repo/github/romnn/screenyap"
        ><img alt="dependency status" src="https://deps.rs/repo/github/romnn/screenyap/status.svg"
    /></a>
</p>

<p align="center">
    <br />
    <picture>
        <source
            media="(prefers-color-scheme: light)"
            srcset="https://raw.githubusercontent.com/romnn/screenyap/main/docs/screenshots/hero-light.png"
        />
        <img
            width="90%"
            alt="A pricing page in a window, with a red rectangle drawn around three buttons that do not line up, a red line under a note, and a small recording pill at the bottom of the screen"
            src="https://raw.githubusercontent.com/romnn/screenyap/main/docs/screenshots/hero.png"
        />
    </picture>
    <br />
    A recording in progress: the buttons to align, the note to reword, and the pill counting the time.
    <br /><br />
</p>

Press a key, say what is wrong, and draw on the screen to point at it.
`screenyap` writes the video, a transcript, and a still and a strip of frames for every drawing into one folder, and puts the folder's path on your clipboard to paste to Claude Code, Codex or any agent that reads files.

**Good for:**

- **UI problems** that are quicker to point at than to describe: spacing, alignment, overflow.
- **Design feedback** on a running app: what to move, resize, reword or remove.
- **Bugs you can show:** do it while you explain what you expected instead.

**Not for:**

- **Screencasts for people:** there is no editing, hosting or sharing.
- **Windows**, which it does not support.

## Install

Pick one:

```bash
# With Homebrew, on macOS and Linux
brew install --cask romnn/tap/screenyap

# From source on macOS, which compiles it and takes a few minutes
cargo install --locked --git https://github.com/romnn/screenyap screenyap
```

On Linux it needs Ubuntu 22.04 or newer, Debian 12 or newer, or another system with glibc 2.35 and libstdc++ 12, and the client libraries of PulseAudio and PipeWire, which desktops come with (`libpulse0` and `libpipewire-0.3-0` on Ubuntu 22.04).
On x86-64 it needs a CPU with AVX2.
Everything else it records with is in the binary.

It records with any GPU, encoding the video on the CPU.
With an NVIDIA GPU and its driver it encodes on the GPU instead, so a busy machine does not slow the recording down.

<details>
<summary><strong>Building from source</strong>, with the packages the build needs<br /></summary>
<br />

It needs Rust 1.96 or newer, CMake and Clang.
On Linux it also needs pkg-config and [Docker](https://docs.docker.com/engine/install/), which builds the GStreamer that goes into the binary, once and in about ten minutes:

```bash
git clone https://github.com/romnn/screenyap && cd screenyap
docker build --output type=local,dest=target/gstreamer gstreamer
cargo build --release
```

</details>

It runs on:

- **Linux with GNOME on Wayland**, where it is developed.
  Before GNOME 46, as on Ubuntu 22.04 and Debian 12, drawings show only over X11 windows there.
- **KDE Plasma, Sway and Hyprland on Wayland**, tested in headless sessions and not on a real desktop yet.
  <kbd>Ctrl</kbd>+<kbd>Super</kbd>+<kbd>W</kbd> lets you drag out the area to record there.
- **Linux X11 sessions** that run a compositing manager, which the drawings need.
- **macOS 15 or newer**, tested on GitHub's Macs and not on a real desk yet.

## Example

1. Let `screenyap` see the recording keys, once per computer:

    ```bash
    screenyap setup
    ```

    On Linux it asks for your password once to add `/etc/udev/rules.d/70-screenyap.rules`, with no logout.
    For a session over SSH, `screenyap setup --keyboard-access input-group` adds you to the `input` group instead, from your next login.
    On macOS it asks for Accessibility, Screen Recording and the microphone.

2. Start it, and leave it running:

    ```bash
    screenyap
    ```

3. Tap <kbd>Alt</kbd> twice and talk.
   Hold <kbd>Ctrl</kbd> and drag to draw where you mean.
   Tap <kbd>Alt</kbd> twice again to stop.
   On Wayland, the first recording of each monitor may ask to share it.
   On Sway, `xdg-desktop-portal-wlr` 0.9 and newer asks before every recording.
   To let it remember, add the line `XDPW_PERSIST_MODE=permanent` to `~/.config/environment.d/xdg-desktop-portal-wlr.conf`.
   Every app that shares your screen through this portal can then keep its permission.
   With systemd, this applies it at once:

    ```bash
    systemctl --user daemon-reload
    systemctl --user restart xdg-desktop-portal-wlr.service
    ```

4. The folder's path is on your clipboard:

    ```text
    ~/Videos/screenyap/2026-12-04_17-40-34/
    ├── recording.arec           the transcript, and one moment per drawing and click
    ├── recording.mp4            the video with your voice, drawings included
    └── frames/
        ├── 000000001876.jpg             the still for the rectangle
        ├── 000000001850-1-crop.png      the still, around the rectangle
        ├── 000000001850-1-strip.jpg     the frames around it, before and after
        ├── 000000003793.jpg             the still for the pen stroke
        ├── 000000003760-2-crop.png      the still, around the pen stroke
        └── 000000003760-2-strip.jpg     the frames around it, before and after
    ```

5. Paste it to your agent:

    ```text
    Read ~/Videos/screenyap/2026-12-04_17-40-34/recording.arec and fix what I pointed at.
    ```

`recording.arec` is a Markdown file that tells the agent how to read the folder.
Each drawing is a moment with its time, its place on the screen, its still and the still's crop around the drawing, a strip of the frames around it, and what you said while you drew it.
Whatever you said away from every drawing links a frame of the screen from when you began saying it, unless the disk is nearly full.
Each click is a moment too, marked in the transcript, so the agent knows where to look for what it changed; clicks are logged on macOS and in X11 sessions, not under Wayland.

The folder appears once the recording is finished.
Until then the take is in `~/.local/state/screenyap/takes` on Linux, or where `XDG_STATE_HOME` says, and in `~/Library/Application Support/screenyap/takes` on macOS.
If screenyap is killed before that, it finishes the take from its video when it starts again with the same configuration, and says where it is.
`screenyap recover <FOLDER>` finishes it without starting screenyap.

## Keys

<div align="center">

| Keys | What they do |
| --- | --- |
| Tap <kbd>Alt</kbd> twice | Start or stop recording a screen |
| <kbd>Ctrl</kbd>+<kbd>Super</kbd>+<kbd>W</kbd> | Start or stop recording a window or an area |
| <kbd>Ctrl</kbd>+<kbd>Super</kbd>+<kbd>H</kbd> | Hide the drawings and the pill and, on Linux, pause the recording; again to go on |
| Hold <kbd>Ctrl</kbd> and drag | Draw with a pen |
| Hold <kbd>Ctrl</kbd>+<kbd>Shift</kbd> and drag | Draw a rectangle |
| Hold <kbd>Ctrl</kbd>+<kbd>Alt</kbd> and drag | Erase |
| Hold <kbd>Ctrl</kbd> and right-click | Clear every drawing |
| Click the red icon in the top bar | Stop recording |

</div>

<kbd>Super</kbd> is the <kbd>Command</kbd> key on macOS, and <kbd>Alt</kbd> is <kbd>Option</kbd>.
The window key records the focused window where the desktop names it, and otherwise lets you drag out an area; a right-click cancels.
Drawing works only while a recording runs, and the drawings are gone when it stops.

## Configuration

Every setting is optional.
`screenyap` reads `~/.config/screenyap/config.toml` on Linux and `~/Library/Application Support/screenyap/config.toml` on macOS, or the file `--config` names:

```toml
# Where finished recordings go.
# On another disk than your home folder, they arrive as `.screenyap-*` first, which a program that
# syncs this folder can leave out.
# The default is ~/Videos/screenyap on Linux and ~/Movies/screenyap on macOS.
output_dir = "~/Videos/screenyap"

# A short chime when a recording starts and stops, kept out of the recording.
sounds = true

# A recording or hiding key is modifiers and one other key, or modifiers tapped twice,
# written twice, such as "Alt Alt"; a drawing key is modifiers only.
# Name a side to tell them apart, such as RightCtrl.
[keys]
record_screen = "Alt Alt"
record_window = "Ctrl+Super+W"
hide = "Ctrl+Super+H"
pen = "Ctrl"
rectangle = "Ctrl+Shift"
eraser = "Ctrl+Alt"

[transcription]
# An OpenAI-compatible API that transcribes speech, such as a local Whisper server.
endpoint = "http://127.0.0.1:28282/v1"
model = "whisper-1"

# The name of an environment variable holding the endpoint's API key, if it needs one.
# api_key_env = "OPENAI_API_KEY"

# The built-in engine, used when the endpoint keeps failing.
# It downloads its model once, about 180 MB, and a 1 MB speech detection model, to
# ~/.cache/screenyap/models.
local_model = "whisper-small"

# The language spoken, as a two-letter code; detected when unset.
# language = "en"

# Terms the speech uses that a transcriber may not know, such as product names, given to
# the endpoint and the built-in engine as a hint to write them as listed.
# vocabulary = ["Eckdaten", "Claude Code"]

[linux]
# How `screenyap setup` lets screenyap read the keyboard; --keyboard-access overrides it.
# "udev-rule" works at once, at this computer only.
# "input-group" works in every session, SSH included, from your next login.
keyboard_access = "udev-rule"
```

Restart `screenyap` after changing it.

<details>
<summary><strong>The GNOME Shell extension</strong>, which takes over drawing on GNOME from your next login</summary>
<br />

On GNOME under Wayland, `screenyap` installs and enables its GNOME Shell extension, which GNOME starts at your next login.
Until then, `screenyap` draws through XWayland.

With the extension, <kbd>Ctrl</kbd>+<kbd>Super</kbd>+<kbd>W</kbd> records the focused window; without it, you drag out the area to record.
To keep it off, disable it in GNOME's Extensions app.

</details>

## License

MIT.
The Linux binary contains x264 and is distributed under the GPL, version 3; its complete source is with [each release](https://github.com/romnn/screenyap/releases).
