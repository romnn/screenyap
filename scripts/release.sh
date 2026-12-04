#!/usr/bin/env bash
# Publishes the archives in dist/ as the GitHub release of the pushed tag, then updates the
# Homebrew cask in romnn/homebrew-tap to point at them.
#
# Needs GITHUB_TOKEN to create the release and TAP_GITHUB_TOKEN to push to the tap.
set -euo pipefail

: "${GITHUB_TOKEN:?}" "${TAP_GITHUB_TOKEN:?}"
version=$(cargo metadata --no-deps --format-version 1 |
	jq -r '.packages[] | select(.name == "screenyap") | .version')
tag="v${version}"
platforms=(darwin_amd64 darwin_arm64 linux_amd64 linux_arm64)

# A tag that does not match the version would publish archives under the wrong name.
if [ -n "${GITHUB_REF_NAME:-}" ] && [ "$GITHUB_REF_NAME" != "$tag" ]; then
	echo "the tag ${GITHUB_REF_NAME} does not match the version ${version}" >&2
	exit 1
fi

declare -A sha
for platform in "${platforms[@]}"; do
	archive="dist/screenyap_${version}_${platform}.tar.gz"
	[ -f "$archive" ] || {
		echo "missing ${archive}" >&2
		exit 1
	}
	sha[$platform]=$(sha256sum "$archive" | cut -d' ' -f1)
done
(cd dist && sha256sum ./*.tar.gz | sed 's| \./| |' >checksums.txt)

gh release create "$tag" --verify-tag --title "$tag" --generate-notes \
	dist/*.tar.gz dist/checksums.txt

tap=$(mktemp -d)
trap 'rm -rf "$tap"' EXIT
git clone --depth 1 "https://x-access-token:${TAP_GITHUB_TOKEN}@github.com/romnn/homebrew-tap.git" "$tap"
mkdir -p "$tap/Casks"
cat >"$tap/Casks/screenyap.rb" <<CASK
# This file is written by screenyap's release workflow. DO NOT EDIT.
cask "screenyap" do
  os macos: "darwin", linux: "linux"

  postflight_steps do
    on_macos do
      if_path_exists "/usr/bin/xattr" do
        run "/usr/bin/xattr",
            args:         ["-dr", "com.apple.quarantine", "{{staged_path}}/screenyap"],
            must_succeed: false
      end
    end
  end

  version "${version}"

  on_macos do
    on_intel do
      sha256 "${sha[darwin_amd64]}"
      url "https://github.com/romnn/screenyap/releases/download/v#{version}/screenyap_#{version}_darwin_amd64.tar.gz"
    end
    on_arm do
      sha256 "${sha[darwin_arm64]}"
      url "https://github.com/romnn/screenyap/releases/download/v#{version}/screenyap_#{version}_darwin_arm64.tar.gz"
    end
  end

  on_linux do
    on_intel do
      sha256 "${sha[linux_amd64]}"
      url "https://github.com/romnn/screenyap/releases/download/v#{version}/screenyap_#{version}_linux_amd64.tar.gz"
    end
    on_arm do
      sha256 "${sha[linux_arm64]}"
      url "https://github.com/romnn/screenyap/releases/download/v#{version}/screenyap_#{version}_linux_arm64.tar.gz"
    end
  end

  name "screenyap"
  desc "Talk and draw on your screen for a coding agent"
  homepage "https://github.com/romnn/screenyap"

  livecheck do
    skip "Auto-generated on release."
  end

  binary "screenyap"

  caveats <<~EOS
    On Linux, screenyap records through the system's GStreamer. On Debian and Ubuntu:
      sudo apt install gstreamer1.0-pipewire gstreamer1.0-plugins-good \\\\
        gstreamer1.0-plugins-ugly gstreamer1.0-libav
    Then run \`screenyap setup\` once.
  EOS
end
CASK
git -C "$tap" add Casks/screenyap.rb
git -C "$tap" -c user.name=romnn -c user.email=contact@romnn.com \
	commit -m "chore(screenyap): release ${version}"
git -C "$tap" push origin HEAD:main
