#!/usr/bin/env bash
# Packs the complete source of the Linux binary into dist/, which the GPL asks to publish with it:
# this commit, the crates it uses in vendor/, and the sources of the static GStreamer.
set -euo pipefail

version=$(cargo metadata --no-deps --format-version 1 |
	jq -r '.packages[] | select(.name == "screenyap") | .version')
name="screenyap_${version}_source"

mkdir -p dist target
work=$(mktemp -d "$PWD/target/source.XXXXXX")
trap 'rm -rf "$work"' EXIT
git archive --prefix="$name/" HEAD | tar -x -C "$work"
mkdir "$work/$name/vendor"
cargo vendor --locked --versioned-dirs "$work/$name/vendor/crates" >"$work/$name/vendor/config.toml"
docker build --target sources --output "type=local,dest=$work/$name/gstreamer" gstreamer
tar -czf "dist/$name.tar.gz" -C "$work" "$name"
echo "dist/$name.tar.gz"
