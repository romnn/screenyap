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

cargo build --release --locked --package screenyap

# The files sit at the archive's root, where the cask's `binary "screenyap"` finds them.
staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
cp target/release/screenyap LICENSE README.md "$staging"
mkdir -p dist
archive="dist/screenyap_${version}_${os}_${arch}.tar.gz"
tar -czf "$archive" -C "$staging" screenyap LICENSE README.md
echo "$archive"
