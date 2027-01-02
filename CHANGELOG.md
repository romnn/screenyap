# Changelog

## Unreleased

- **On Linux, a disk that hangs for some seconds no longer costs a recording pictures.** Up to 500 MB of finished video wait for it in memory.
- **In X11 sessions on NVIDIA, recordings no longer flash a wrong picture of the desktop,** such as the lower windows without the upper ones.
- **In X11 sessions on a busy computer, the picture of a recording keeps in step with its sound and drawings.** It could be ahead by as long as the desktop took to answer.
||||||| parent of e451962 (feat(overlay): show the recording pill on macOS, and only to the user)
- **On macOS, a recording pill with the elapsed time shows at the bottom of what is recorded,** as on Linux, but only on your screen: the video is without it.
- **On Wayland, screenyap logs when the desktop may ask again to share a monitor.** The README says how Sway can remember your choice.

## v0.3.1

- **A power cut loses about the last two seconds of a recording,** instead of up to half a minute or all of a short one.
- **A recording that a power cut broke off opens once screenyap has finished it.** Players could refuse the whole video when it broke off at an unlucky place.
- **A recording appears in `output_dir` when it is finished,** instead of growing there. Recording needs room on the disk with your home folder now, and screenyap finishes a take that was left behind when it starts again.
- **On macOS, a recording no longer ends by itself after a few seconds.** `recording.mp4` is a QuickTime movie there now.
- **On macOS, `screenyap recover` no longer takes the first second of a recording that was cut off for the whole.**
- **On macOS, a click no longer cancels choosing the area for a window recording,** as on Linux: drag out the area, or right-click to cancel.
- **On KDE Plasma, recordings start.**
- **Under Wayland, moving, turning or scaling a monitor no longer makes the desktop ask again to share it,** also when a laptop is docked. KDE Plasma still asks when a monitor's upper left corner has moved.
- **The Linux binary also runs on Ubuntu 22.04, Debian 12 and other systems with glibc 2.35 or newer.** It needed glibc 2.39.
- **Under Wayland, a recording that starts on a busy machine no longer shows only a few pictures a second for its whole length.**
- **The picture of a drawing shows it to its end.** The last part of a quick stroke could be missing.
- **Under Wayland, a rare deadlock no longer freezes a recording and keeps it from stopping.**
- **Under Wayland, a recording whose screen goes away ends and is saved, instead of never finishing.** That happens when the sharing is ended from the desktop, or PipeWire restarts.
- **In X11 sessions, a recording logs clicks, as on macOS.** Each press of a mouse button that reaches an app is a moment in `recording.arec` with its time and place; Wayland sessions still log none.
- **A pen stroke drawn after clearing or erasing one no longer counts as part of it.** The two shared one moment, which had no picture.
- **On GNOME, a screen recording shows the monitor you are working on instead of the one shared first.** Each monitor asks once to be shared; log out and back in to load the extension's update.
- **On KDE Plasma, Sway and Hyprland too, a screen recording shows the monitor you are working on instead of the one shared last.** The desktop may ask once for each monitor to be shared.
- **On GNOME, the window key lets you drag out an area when no window has focus,** as it does elsewhere.
- **A stroke still being drawn when the recording stops is part of it, instead of being lost.** On GNOME, log out and back in to load the extension's update.
- **On Linux, a notification service that hangs no longer keeps every later recording from being finished.** screenyap goes on after 10 seconds without an answer.
- **A drawing outside the recording is announced instead of being dropped without a word.**
- **On GNOME versions before 46, screenyap says that its extension does not support them, instead of asking to log out and back in.**
- **On Linux, a recording whose video encoder is slower than the screen holds about 0.5 GB of waiting frames.** At 2560×1440 it was 2.6 GB.
- **On Linux, a recording that fails to start no longer leaves a folder with an empty video.**
- **On macOS, sound recorded while the machine is too busy to encode is no longer dropped.**
- **On macOS, a recording that the system ended early says so and why, instead of calling itself complete.**
- **Pressing a recording key again while a recording starts takes the start back,** with the desktop's dialog or the area being chosen, instead of stopping the recording as soon as it runs.
- **Quitting screenyap finishes and delivers the recording, however it is asked to:** Ctrl-C, `kill`, a closed terminal, or a stop by the system. A second Ctrl-C or `kill` quits at once.
- **Drawing works on Sway and Hyprland.** Clicks reach the apps during a recording, nothing is blurred, the first stroke after pressing the keys draws, a recording of a still screen starts, and the folder's path reaches the clipboard.
- **On KDE Plasma, Sway and Hyprland, drawings and the recording pill are sharp on every monitor, whatever its scale.**
- **On Sway, a rotated monitor is recorded the way you see it, with its drawings,** instead of on its side.
- **On Sway, a monitor in 10-bit color is recorded,** instead of failing to start.
- **On Hyprland, drawings are in place on scaled monitors and on every monitor.** It needs xdg-desktop-portal-hyprland 1.4 or newer.
- **On Hyprland, changing the resolution during a recording ends and saves it,** instead of leaving a video that does not play.
- **In X11 sessions, a fast pen stroke takes about half the processor time.** Drawings are painted at most once for each picture the screen shows.
- **On Linux, a recording whose video encoder fails keeps everything recorded until then, even when that is less than a second.** It says what failed.
- **A recording that fills the disk ends while there is still room for its drawings and transcript, instead of losing them.** screenyap needs 512 MB free to record, and says so.
- **A transcription request that gets no answer is given up after two minutes instead of twenty.** The built-in Whisper then transcribes the recording.
- **On Linux, a recording whose microphone delivers its first audio at once starts,** instead of sometimes failing with the message that the microphone delivered none.

## v0.3.0

- **Pressing Shift just after a drag has begun makes it a rectangle from where it started, instead of leaving a dot.** Alt makes it the eraser in the same way.
- **A recording stopped right after it started no longer plays its start chime last.** A chime that is late is skipped once the next one is due.
- **Breaking: on Linux, `cargo install --git` no longer builds screenyap.** Install it with Homebrew or from the release archive, or build a checkout as the README describes.
- **On Linux, nothing has to be installed to record: GStreamer and the video encoders are in the binary.** Besides glibc it needs only the client libraries of PulseAudio and PipeWire, which desktops come with. The binary is under the GPL, since it contains x264; screenyap's source stays MIT.
- **The start chime plays only once the recording runs, so a recording that fails to start no longer chimes.**
- **In X11 sessions, recording a large screen shows about twice as many pictures a second and slows the desktop far less.**
- **In X11 sessions, a stroke draws from its press on, also right after its keys go down on a busy machine, and the ink keeps up with a fast mouse.**
- **In X11 sessions, the recording pill and the ink follow the desktop's scale instead of being tiny on a high-density screen.**
- **On Ubuntu 24.04, an NVIDIA GPU encodes the video instead of leaving it to the CPU.**
- **Pen strokes drawn one soon after another near each other, such as an icon or an arrow, are one moment, with one frame, crop and strip and a caption quoting what was said across them.** A rectangle stays a moment of its own.
- **The transcript no longer holds sentences the transcription endpoint repeated or made up in pauses.** The endpoint now hears only the speech, in slices of at most 28 s, as the built-in Whisper does.
- **On GNOME, drawing keeps up with the pointer as a stroke grows long or a rectangle grows large.**
- **On GNOME, pressing the drawing chord during a drag in an app no longer takes that drag from the app.**

## v0.2.0

- **Breaking:** **A take's stills, frame strips and frames of speech are JPEG, so its `frames/` folder takes about a third of the space.** They are named `.jpg`; the crops stay `.png`.
- **On macOS, clicks are logged: each is a moment in `recording.arec`, with its position, and marked in the transcript.**
- **On macOS, hiding the drawings now cuts the hidden stretch out of the video and the audio, as on Linux, and the stop chime is no longer recorded.**
- **On a busy Linux machine the video now starts with the audio and runs up to the stop, and a moment's frame strip no longer shows a frame from before a skipped stretch as one inside it.**
- **On Linux, a microphone that stops delivering no longer holds back the video or the stop; its stretch plays as silence.**
- **What you say away from every drawing gets a frame of the screen too, linked from its transcript line, so a remark about a scroll or an animation has a picture of what it refers to.**
- **On Linux with an NVIDIA GPU, the video is encoded on the GPU, so recording takes far less CPU and keeps up while the machine is busy.** Without one, or when it cannot encode, screenyap encodes with x264 as before.
- **Each drawing also gets its still cropped around it at full resolution, and its frame strip shows that region from the second before and the second after the drawing, so the strip is legible and the drawing stands out from other red boxes on the screen.** The moment's `crop_url` names the crop.
- **The built-in Whisper no longer writes lines nobody said into a silent or noisy stretch.** Audio in which speech detection finds no speech is not transcribed.
- **A crash while a recording's `recording.arec` is written no longer leaves a cut-off document that `screenyap recover` refuses to replace.**
- **A recording made while the machine is busy keeps its full length and its times, and its drawings' stills are no longer missed while the capture catches up.** The video drops frames the encoder cannot keep up with instead of losing seconds, and a drawing left without a still is logged as a warning.
- **Names and terms you list are far more likely to be transcribed as you spell them, and the language can be fixed instead of detected.** `transcription.vocabulary` and `transcription.language`, given to the endpoint and to the built-in Whisper.
- **Each drawing also gets a frame strip: eight small frames from a second before it to a second after it, so layout shifts and flicker show without the video.**
- **Each drawing's caption quotes the words said while it was drawn, not the whole sentence around it, so drawings made during one sentence get their own words.**

## v0.1.1

- **The built-in Whisper transcribes a quiet microphone, and the stretches between speech are muted for it.** It downloads a 1 MB speech detection model the first time it runs.
- **A transcription endpoint that fails is asked again, and if it keeps failing, the built-in Whisper transcribes the recording.** Before, only an endpoint that could not be reached at all fell back.
- **Stopping a recording answers at once with the chime and a notification, and the recording is saved in the background however busy the machine is.** A press while it saves starts nothing; a recording whose capture failed is still delivered, marked partial.
- **A recording is written to disk as it goes, so it plays up to its last second even when screenyap crashes or a stop never finishes.** `recording.mp4` is now a fragmented MP4.
- **The microphone keeps every word while the machine is busy, and the transcript stays aligned with the video where audio was lost.**
- **`screenyap recover <FOLDER>` finishes the folder of a take that did not finish: it transcribes the video and writes `recording.arec`.** The document is Partial and says the drawings were lost.
- **The recording pill is a third larger, so its time reads at a glance.**
- **A red record icon shows in the GNOME top bar and the macOS menu bar while a recording runs, and a click on it stops the recording.** On GNOME it needs the extension's update, which loads at the next login.

## v0.1.0

- **The log names the configuration and shortcuts in effect, the transcription engine that ran and how long it took, and each recording's length, drawings and stills.**
- **A double tap of Alt (Option on macOS) starts and stops a screen recording, Ctrl+Super+W a window recording, and Ctrl+Super+H hides the drawings.** A shortcut can be one modifier tapped twice, such as `record_screen = "Alt Alt"`; the log names each shortcut screenyap recognizes.
- **Drawing on GNOME keeps working over Wayland windows after an update, before the next login, and says when it cannot.** A notification names the cause when a take has to draw through XWayland.
- **Choosing an area for a window recording says how, and a plain click no longer cancels it.** Drag out the area; right-click cancels.
- **Clicking the "Recording ready" notification on Linux opens the recording's folder.**
- **A key hides the drawings and the recording pill during a recording and pauses it, and shows them again.** On Linux the hidden stretch is cut out of the video and the audio; macOS keeps recording for now. `keys.hide`.
- **A small pill at the bottom of the recorded area shows that a recording runs and for how long.** On Linux it is in the video, and `recording.arec` tells the agent so.
- **Drawing on Linux keeps up with the pointer while recording.** The encoder runs four threads instead of waking about two dozen every frame, which starved the compositor on machines with many cores.
- **screenyap installs with Homebrew on macOS and Linux.** `brew install --cask romnn/tap/screenyap`
- **Recordings on Linux keep text sharp while the screen moves, and a mostly still screen takes a few MB per minute.** They were capped at 2 Mbit/s, which turned moving text into blocks.
- **A short chime plays when a recording starts and stops, while the microphone is off.** Set `sounds = false` to turn it off.
- **`screenyap setup` lets screenyap read the keyboard on Linux with one password prompt, without logging out.**
- **`screenyap setup` can add you to the `input` group instead of installing a udev rule.** Set `keyboard_access = "input-group"` under `[linux]`, or pass `--keyboard-access input-group`.
- **screenyap records X11 sessions: the monitor under the pointer, and the focused window on the window chord.** X11 needs a compositing manager running.
