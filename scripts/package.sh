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
export GGML_NATIVE=OFF
# These builds have a directory of their own, since Cargo tracks neither that variable nor the
# system it runs on.
build=(build --release --locked --package screenyap --target-dir target/dist)
if [ "$os" = linux ]; then
	image=$(docker build --quiet --target screenyap gstreamer)
	# The crates already downloaded, without the machine's Cargo settings.
	crates="${CARGO_HOME:-$HOME/.cargo}"
	mkdir -p "$crates/registry" "$crates/git"
	# Compiled on the oldest system it supports, then started there with that system's libraries.
	# Cargo runs as the checkout's owner, which is root in a container of rootless Docker.
	docker run --rm --volume "$PWD:$PWD" --workdir "$PWD" \
		--volume "$(rustc --print sysroot):/rust:ro" --env PATH=/rust/bin:/usr/bin:/bin \
		--tmpfs /cargo:mode=1777 --env CARGO_HOME=/cargo \
		--volume "$crates/registry:/cargo/registry" --volume "$crates/git:/cargo/git" \
		--env GGML_NATIVE "$image" sh -ec '
			setpriv --reuid "$(stat -c %u .)" --regid "$(stat -c %g .)" --clear-groups cargo "$@"
			target/dist/release/screenyap --version
		' sh "${build[@]}"
else
	cargo "${build[@]}"
fi

files=(-C "$PWD/target/dist/release" screenyap -C "$PWD" LICENSE README.md
	-C "$PWD/crates/screenyap/assets" LICENSE-Inter.txt)
if [ "$os" = linux ]; then
	files+=(-C "$PWD/gstreamer" NOTICE.md -C "$PWD/target/gstreamer" licenses)
	# Anything else the binary loads from the system may be missing on a user's machine.
	dynamic=$(readelf --dynamic target/dist/release/screenyap)
	unexpected=$(sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' <<<"$dynamic" |
		grep -vE '^(ld-linux-.*|libc|libm|libgcc_s|libstdc\+\+|libpulse|libpipewire-0\.3)\.so\.[0-9]+$' || true)
	if [ -n "$unexpected" ]; then
		echo "the binary needs libraries of the system it should contain: $unexpected" >&2
		exit 1
	fi
fi

# The files sit at the archive's root, where the cask's `binary "screenyap"` finds them; the
# binary embeds the Inter font, whose license travels with it.
mkdir -p dist
archive="dist/screenyap_${version}_${os}_${arch}.tar.gz"
tar -czf "$archive" "${files[@]}"
echo "$archive"
