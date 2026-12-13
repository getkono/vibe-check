#!/usr/bin/env bash
# Render the getkono/homebrew-tap formula for one release from its SHA256SUMS.
#
#   dist/formula.sh VERSION SHA256SUMS > vibe-check.rb
#
# Run by the `tap` job in .github/workflows/release-binaries.yml, for stable
# releases only. Fails rather than render a formula with a missing digest.
set -euo pipefail

version="$1"
sums="$2"

sha() {
  local asset="vibe-check-${version}-$1.tar.gz" digest
  digest="$(awk -v a="$asset" '{ n = $2; sub(/^\*/, "", n) } n == a { print $1 }' "$sums")"
  if ! grep -Eqx '[0-9a-f]{64}' <<<"$digest"; then
    echo "formula: ${sums} has no digest for ${asset}" >&2
    return 1
  fi
  printf '%s' "$digest"
}

mac_arm="$(sha aarch64-apple-darwin)"
mac_intel="$(sha x86_64-apple-darwin)"
linux_arm="$(sha aarch64-unknown-linux-musl)"
linux_intel="$(sha x86_64-unknown-linux-musl)"

cat <<EOF
# Written by getkono/vibe-check's release workflow (dist/formula.sh) on every
# stable release. Edit that script, not this file.
class VibeCheck < Formula
  desc "Opinionated polyglot check runner that replaces hand-written CI workflows"
  homepage "https://github.com/getkono/vibe-check"
  version "${version}"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/getkono/vibe-check/releases/download/v#{version}/vibe-check-#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "${mac_arm}"
    end
    on_intel do
      url "https://github.com/getkono/vibe-check/releases/download/v#{version}/vibe-check-#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "${mac_intel}"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/getkono/vibe-check/releases/download/v#{version}/vibe-check-#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "${linux_arm}"
    end
    on_intel do
      url "https://github.com/getkono/vibe-check/releases/download/v#{version}/vibe-check-#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "${linux_intel}"
    end
  end

  def install
    bin.install "vibe-check"
    bin.install "cargo-vibe-check"
  end

  test do
    assert_match "vibe-check #{version}", shell_output("#{bin}/vibe-check --version")
  end
end
EOF
