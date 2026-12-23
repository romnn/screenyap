#!/usr/bin/env bash
# Packs the complete source of the Linux binary into dist/, which the GPL asks to publish with it:
# this commit, the crates it uses in vendor/, and the static GStreamer's in gstreamer/sources/.
set -euo pipefail

version=$(cargo metadata --no-deps --format-version 1 |
	jq -r '.packages[] | select(.name == "screenyap") | .version')
name="screenyap_${version}_source"

mkdir -p dist target
work=$(mktemp -d "$PWD/target/source.XXXXXX")
trap 'rm -rf "$work"' EXIT
git archive --prefix="$name/" HEAD | tar -x -C "$work"
mkdir "$work/$name/gstreamer/sources"
# As one stream, since Docker is slow to write this many files one by one.
docker build --target sources --output - gstreamer | tar -x -C "$work/$name/gstreamer/sources"
# Cargo prints the settings that make it build from the vendored crates.
settings=$(cd "$work/$name" && cargo vendor --locked --versioned-dirs vendor)
printf '\n%s\n' "$settings" >>"$work/$name/.cargo/config.toml"
tar -czf "dist/$name.tar.gz" -C "$work" "$name"
echo "dist/$name.tar.gz"
