#!/usr/bin/env bash
# Install the vibe-check release this ref of the action names, and verify it
# twice: against the SHA256SUMS of the immutable release, and against the
# build-provenance attestation the release workflow signed.
set -euo pipefail

# The only repository and workflow whose binaries this action will run.
REPO="getkono/vibe-check"
SIGNER="${REPO}/.github/workflows/release-binaries.yml"

# GITHUB_ACTION_PATH and RUNNER_TEMP are Windows paths on windows-latest. Git
# Bash tolerates them as arguments but not in every construction (GNU tar reads
# `D:\...` as a remote host), so normalize them once.
ACTION_PATH="$(cygpath -u "$GITHUB_ACTION_PATH" 2>/dev/null || printf '%s' "$GITHUB_ACTION_PATH")"
TEMP_DIR="$(cygpath -u "$RUNNER_TEMP" 2>/dev/null || printf '%s' "$RUNNER_TEMP")"

summary() { printf '%s\n' "$*" >> "$GITHUB_STEP_SUMMARY"; }
out() { printf '%s\n' "$*" >> "$GITHUB_OUTPUT"; }

# --- a caller-supplied binary -----------------------------------------------
# Environment, not an input. Nothing is verified: whoever supplied the bytes owns
# their provenance, and the summary says so rather than implying a check.
if [ -n "${VIBE_CHECK_BINARY:-}" ]; then
  if [ ! -x "$VIBE_CHECK_BINARY" ]; then
    echo "::error::VIBE_CHECK_BINARY=${VIBE_CHECK_BINARY} is not an executable file"
    exit 1
  fi
  out "path=${VIBE_CHECK_BINARY}"
  out "version=$("$VIBE_CHECK_BINARY" --version | awk '{print $2}')"
  summary "### vibe-check"
  summary ""
  summary "Binary supplied by \`VIBE_CHECK_BINARY\` (\`${VIBE_CHECK_BINARY}\`); not downloaded and **not verified**."
  exit 0
fi

# --- which release this ref names -------------------------------------------
# The version in the action's own tree. Every release tag `vX.Y.Z` is cut at a
# commit whose `[workspace.package] version` is X.Y.Z (the release workflow
# asserts it), so a tag, the moving `v0`, and a commit SHA of either all name
# the same release without the tree having to carry anything about binaries
# built after it.
version="$(awk '
  /^\[workspace\.package\]/ { p = 1; next }
  /^\[/                       { p = 0 }
  p && /^version[[:space:]]*=/ { split($0, q, "\""); print q[2]; exit }
' "${ACTION_PATH}/Cargo.toml")"
if ! grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?' <<<"$version"; then
  echo "::error::could not read [workspace.package] version from the action's Cargo.toml (got '${version}')"
  exit 1
fi
tag="v${version}"

case "${RUNNER_OS}/${RUNNER_ARCH}" in
  Linux/X64) target=x86_64-unknown-linux-musl ;;
  Linux/ARM64) target=aarch64-unknown-linux-musl ;;
  macOS/X64) target=x86_64-apple-darwin ;;
  macOS/ARM64) target=aarch64-apple-darwin ;;
  Windows/X64) target=x86_64-pc-windows-msvc ;;
  *)
    echo "::error::no vibe-check binary for ${RUNNER_OS}/${RUNNER_ARCH}; set VIBE_CHECK_BINARY to one you built"
    exit 1
    ;;
esac
asset="vibe-check-${version}-${target}.tar.gz"

# --- download, anonymously --------------------------------------------------
# The release is public, so a token buys nothing for the download itself.
# Retried with backoff: a slow CDN must not fail someone else's pull request.
# `--fail` throughout, so an HTML error page is never mistaken for a file.
base="https://github.com/${REPO}/releases/download/${tag}"
work="${TEMP_DIR}/vibe-check-${version}"
mkdir -p "$work"
fetch() {
  local name="$1" attempt
  for attempt in 1 2 3 4 5; do
    if curl -fsSL --connect-timeout 10 --max-time 300 -o "${work}/${name}" "${base}/${name}"; then
      return 0
    fi
    echo "download of ${name} failed (attempt ${attempt}); retrying" >&2
    sleep "$((attempt * attempt * 3))"
  done
  echo "::error::could not download ${base}/${name}"
  {
    echo "This ref of the action names release ${tag}. If that release does not"
    echo "exist, the ref is not a release: pin a release tag (or its commit SHA),"
    echo "or set VIBE_CHECK_BINARY to a binary you built."
  } >&2
  return 1
}
fetch "$asset"
fetch SHA256SUMS

# --- verify: digest ---------------------------------------------------------
expected="$(awk -v a="$asset" '{ n = $2; sub(/^\*/, "", n) } n == a { print $1 }' "${work}/SHA256SUMS")"
if [ -z "$expected" ]; then
  echo "::error::${tag}'s SHA256SUMS has no row for ${asset}"
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "${work}/${asset}" | cut -d' ' -f1)"
else
  actual="$(shasum -a 256 "${work}/${asset}" | cut -d' ' -f1)"
fi
if [ "$actual" != "$expected" ]; then
  echo "::error::digest mismatch for ${asset}: SHA256SUMS says ${expected}, downloaded ${actual}. Do not re-run; report it."
  exit 1
fi

# --- verify: provenance -----------------------------------------------------
# The digest proves the bytes are the ones the release lists. The attestation
# proves the release workflow in this repository built them. No fallback when
# `gh` is missing: an unverified binary is what VIBE_CHECK_BINARY is for.
if ! command -v gh >/dev/null 2>&1; then
  echo "::error::the GitHub CLI (gh) is not on PATH, so the build attestation cannot be verified; install it or set VIBE_CHECK_BINARY"
  exit 1
fi
if ! gh attestation verify "${work}/${asset}" --repo "$REPO" --signer-workflow "$SIGNER" >"${work}/attestation.log" 2>&1; then
  cat "${work}/attestation.log" >&2
  echo "::error::${asset} has no valid build-provenance attestation from ${SIGNER}. Do not re-run; report it."
  exit 1
fi

# --- unpack -----------------------------------------------------------------
ext=""
if [ "$RUNNER_OS" = "Windows" ]; then ext=".exe"; fi
stage="${work}/bin"
mkdir -p "$stage"
tar -xzf "${work}/${asset}" -C "$stage" --strip-components=1
bin="${stage}/vibe-check${ext}"
chmod +x "$bin" 2>/dev/null || true

reported="$("$bin" --version | awk '{print $2}')"
if [ "$reported" != "$version" ]; then
  echo "::error::${asset} reports version '${reported}', not ${version}"
  exit 1
fi

out "path=${bin}"
out "version=${version}"
# Later steps in the caller's job can run `vibe-check` too.
# GITHUB_PATH is read by the runner, so it gets the native form.
if command -v cygpath >/dev/null 2>&1; then
  cygpath -w "$stage" >> "$GITHUB_PATH"
else
  printf '%s\n' "$stage" >> "$GITHUB_PATH"
fi

summary "### vibe-check ${version}"
summary ""
summary "| | |"
summary "|---|---|"
summary "| release | \`${tag}\` |"
summary "| target | \`${target}\` |"
summary "| sha256 | \`${actual}\` (matches the release's SHA256SUMS) |"
summary "| provenance | attested by \`${SIGNER}\` |"
summary ""
