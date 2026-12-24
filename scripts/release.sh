#!/usr/bin/env bash
# Publishes the archives in dist/ as the GitHub release of the pushed tag, then points the
# Homebrew cask in romnn/homebrew-tap at them.
#
# Needs GITHUB_TOKEN to publish the release and TAP_GITHUB_TOKEN to push to the tap.
# Running it again for the same tag finishes a release that failed halfway.
#
# With --dry-run it publishes nothing: it checks the archives, writes dist/checksums.txt and the
# cask to dist/screenyap.rb, and checks the cask's Ruby syntax, so a pull request finds what would
# fail a tag's release.
set -euo pipefail

dry_run=false
if [ "${1:-}" = "--dry-run" ]; then
	dry_run=true
else
	: "${GITHUB_TOKEN:?}" "${TAP_GITHUB_TOKEN:?}"
fi
version=$(cargo metadata --no-deps --format-version 1 |
	jq -r '.packages[] | select(.name == "screenyap") | .version')
tag="v${version}"

# A tag that does not match the version would publish archives under the wrong name.
if ! $dry_run && [ -n "${GITHUB_REF_NAME:-}" ] && [ "$GITHUB_REF_NAME" != "$tag" ]; then
	echo "the tag ${GITHUB_REF_NAME} does not match the version ${version}" >&2
	exit 1
fi

declare -A sha
archives=()
: >dist/checksums.txt
for platform in darwin_amd64 darwin_arm64 linux_amd64 linux_arm64; do
	name="screenyap_${version}_${platform}.tar.gz"
	[ -f "dist/$name" ] || {
		echo "missing dist/${name}" >&2
		exit 1
	}
	archives+=("dist/$name")
	sha[$platform]=$(sha256sum "dist/$name" | cut -d' ' -f1)
	echo "${sha[$platform]}  ${name}" >>dist/checksums.txt
done
# The Linux binaries are under the GPL, so they are never published without their source.
source="screenyap_${version}_source.tar.gz"
[ -f "dist/$source" ] || {
	echo "missing dist/${source}" >&2
	exit 1
}
archives+=("dist/$source")
(cd dist && sha256sum "$source") >>dist/checksums.txt

# Writes the cask for the archives' hashes to the path it is given.
write_cask() {
	cat >"$1" <<CASK
# This file is written by screenyap's release workflow. DO NOT EDIT.
cask "screenyap" do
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
    On Linux, screenyap needs Ubuntu 22.04 or newer, or another system with glibc 2.35
    and libstdc++ 12, and the client libraries of PulseAudio and PipeWire, which desktops
    come with.
    On Intel and AMD it needs a CPU with AVX2.
    Then run \`screenyap setup\` once.
  EOS
end
CASK
}

if $dry_run; then
	write_cask dist/screenyap.rb
	ruby -c dist/screenyap.rb >/dev/null
	echo "would release ${tag}: dist/checksums.txt and dist/screenyap.rb are ready"
	exit 0
fi

# The release is created once.
# A rerun replaces the archives only while the release is a draft that a failed run left behind.
# Once published, its archives are what users download, so they stay, and the cask takes its
# hashes from the digests GitHub computed for them.
draft=$(gh release view "$tag" --json isDraft --jq .isDraft 2>/dev/null || echo missing)
case "$draft" in
missing)
	gh release create "$tag" --verify-tag --title "$tag" --generate-notes \
		"${archives[@]}" dist/checksums.txt
	;;
true)
	gh release upload "$tag" --clobber "${archives[@]}" dist/checksums.txt
	gh release edit "$tag" --draft=false
	;;
false)
	# GitHub computes each asset's digest itself; only a well-formed SHA-256 goes into the cask.
	digests=$(gh release view "$tag" --json assets --jq '.assets[] | "\(.name) \(.digest)"')
	for platform in "${!sha[@]}"; do
		digest=$(awk -v name="screenyap_${version}_${platform}.tar.gz" '$1 == name { print $2 }' <<<"$digests")
		if [[ ! "$digest" =~ ^sha256:([0-9a-f]{64})$ ]]; then
			echo "the published release has no SHA-256 digest for ${platform}" >&2
			exit 1
		fi
		sha[$platform]=${BASH_REMATCH[1]}
	done
	;;
esac

tap=$(mktemp -d)
trap 'rm -rf "$tap"' EXIT
cask="$tap/Casks/screenyap.rb"
# The token reaches git through a credential helper, never a URL that git would store or print.
# The helper's shell expands the variable, so it stays out of every argument.
# shellcheck disable=SC2016
tap_git() {
	git -C "$tap" -c credential.helper= \
		-c credential.helper='!f() { echo username=x-access-token; echo "password=${TAP_GITHUB_TOKEN}"; }; f' \
		"$@"
}

# Another release may push to the tap meanwhile, so a rejected push starts over from its new head.
git clone --quiet --depth 1 https://github.com/romnn/homebrew-tap.git "$tap"
for attempt in 1 2 3; do
	published=$(sed -n 's/^  version "\(.*\)"$/\1/p' "$cask" 2>/dev/null || true)
	# A slower run for an older tag never replaces a newer release's cask.
	if [ -n "$published" ] && [ "$published" != "$version" ] &&
		[ "$(printf '%s\n%s\n' "$published" "$version" | sort -V | tail -1)" = "$published" ]; then
		echo "the tap already has screenyap ${published}, newer than ${version}"
		exit 0
	fi
	mkdir -p "$tap/Casks"
	write_cask "$cask"
	if git -C "$tap" diff --quiet -- Casks/screenyap.rb && git -C "$tap" ls-files --error-unmatch Casks/screenyap.rb >/dev/null 2>&1; then
		echo "the tap already points at ${version}"
		exit 0
	fi
	git -C "$tap" add Casks/screenyap.rb
	git -C "$tap" commit --quiet -m "chore(screenyap): release ${version}"
	if tap_git push --quiet origin HEAD:main; then
		exit 0
	fi
	echo "the tap moved; retrying (attempt ${attempt})" >&2
	git -C "$tap" fetch --quiet --depth 1 origin main
	git -C "$tap" reset --quiet --hard origin/main
done
echo "failed to update the tap after 3 attempts" >&2
exit 1
