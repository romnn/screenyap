# What the Linux binary contains

screenyap's own source is under the MIT license.
The Linux binary also contains x264, so the binary as a whole is distributed under the GNU General Public License, version 3 (`licenses/GPL-3`).

It is linked with these libraries, whose licenses are in `licenses/`:

- GStreamer, GLib and FFmpeg, under the GNU Lesser General Public License, version 2.1 or later (`LGPL-2.1`)
- x264, under the GNU General Public License, version 2 or later
- PipeWire's GStreamer plugin, Orc, libffi, PCRE2 and zlib, under permissive licenses
- whisper.cpp and Rust crates, whose licenses are with their sources

You may change any of it and build the binary again.
The complete source, with everything above and the scripts that build it, is `screenyap_<version>_source.tar.gz` beside this archive on <https://github.com/romnn/screenyap/releases>.
