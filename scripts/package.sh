#!/usr/bin/env bash
# Builds the release binary for this machine and packs it into dist/ as the archive the release
# and the Homebrew cask name: screenyap_<version>_<os>_<arch>.tar.gz.
set -euo pipefail

version=$(cargo metadata --no-deps --format-version 1 |
	jq -r '.packages[] | select(.name == "screenyap") | .version')
os=$(uname -s | tr '[:upper:]' '[:lower:]')
case "$(uname -m)" in
x86_64) arch=amd64 ;;
aarch64 | arm64) arch=arm64 ;;
*)
	echo "unsupported architecture $(uname -m)" >&2
	exit 1
	;;
esac

# whisper.cpp otherwise compiles for the build machine's CPU, and the binary would crash on a
# user's CPU that lacks one of its instructions; off, it targets a fixed baseline (AVX2 on x86-64).
# The `dist` profile keeps these builds apart, since Cargo does not track this variable.
export GGML_NATIVE=OFF
cargo build --profile dist --locked --package screenyap

# The files sit at the archive's root, where the cask's `binary "screenyap"` finds them; the
# binary embeds the Inter font, whose license travels with it.
mkdir -p dist
archive="dist/screenyap_${version}_${os}_${arch}.tar.gz"
tar -czf "$archive" -C target/dist screenyap -C "$PWD" LICENSE README.md \
	-C crates/screenyap/assets LICENSE-Inter.txt
echo "$archive"
