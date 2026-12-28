#!/usr/bin/env bash
# Resolve where vibe-check runs from the `config` input, then turn
# `vibe-check ci cache-spec` into the inputs of two actions/cache steps.
set -euo pipefail

out() { printf '%s\n' "$*" >> "$GITHUB_OUTPUT"; }
# A multi-line output, under a delimiter no value can contain.
out_lines() {
  local name="$1" value="$2" delim
  delim="EOF_$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
  printf '%s<<%s\n%s\n%s\n' "$name" "$delim" "$value" "$delim" >> "$GITHUB_OUTPUT"
}
sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1; else shasum -a 256 | cut -d' ' -f1; fi
}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$GITHUB_WORKSPACE"

# --- the configuration ------------------------------------------------------
# vibe-check reads `vibe-check.toml` at the root of the repository it runs in,
# and diffs it against the merge base. So the input names that file, and its
# directory has to be a repository root: a file anywhere else would be silently
# ignored in favour of the root's, which is worse than refusing.
config="${INPUT_CONFIG:-vibe-check.toml}"
if [ "$(basename "$config")" != "vibe-check.toml" ]; then
  echo "::error::config must name a file called vibe-check.toml (got '${config}')"
  exit 2
fi
dir="$(dirname "$config")"
if [ ! -f "$config" ]; then
  echo "::error::no ${config} in the workspace; run \`vibe-check init\` and commit the file, and check out the repository before this action"
  exit 2
fi
if [ -n "$(git -C "$dir" rev-parse --show-prefix 2>/dev/null || echo not-a-repo)" ]; then
  echo "::error::${config} is not at the root of a git checkout; vibe-check reads the configuration at the repository root"
  exit 2
fi
out "repo=${dir}"

# --- the cache spec ---------------------------------------------------------
spec="$("$VIBE_CHECK_BIN" -C "$dir" ci cache-spec)"
version="$(printf '%s' "$spec" | jq -r '.version')"
if [ "$version" != 1 ]; then
  echo "::error::vibe-check ci cache-spec printed format version ${version}; this action reads version 1"
  exit 1
fi

# The result cache is keyed on the head commit and restored by prefix, so it
# stays its own cache: it changes on every run, and the dependency caches
# should be saved only when their inputs change.
results="$(printf '%s' "$spec" | jq -c '[.entries[] | select(.name == "results")] | first // empty')"
if [ -n "$results" ]; then
  out "results-path=$(printf '%s' "$results" | jq -r '.paths[0]')"
  out "results-key=$(printf '%s' "$results" | jq -r '.key')"
  out_lines results-restore-keys "$(printf '%s' "$results" | jq -r '.["restore-keys"][]')"
fi

# Every other entry is folded into one cache, because a composite action has a
# fixed number of steps. Its key hashes every entry's own key, so it changes
# exactly when one of them does, plus the pinned mise version and the runner's
# architecture, which the spec's keys do not carry.
deps="$(printf '%s' "$spec" | jq -c '[.entries[] | select(.name != "results")]')"
if [ "$(printf '%s' "$deps" | jq 'length')" -gt 0 ]; then
  prefix="vibe-check-deps-${RUNNER_OS}-${RUNNER_ARCH}-mise${VIBE_CHECK_MISE_VERSION}-"
  digest="$(printf '%s' "$deps" | jq -r '.[].key' | sha256 | cut -c1-16)"
  # The spec's relative paths (a `target` directory) are relative to the
  # repository; actions/cache reads them relative to the workspace.
  out_lines deps-paths "$(printf '%s' "$deps" | jq -r --arg dir "$dir" '
    .[].paths[]
    | if $dir == "." or test("^(/|~|[A-Za-z]:)") then . else "\($dir)/\(.)" end')"
  # Saved under a run-scoped key and restored newest-first by the
  # `<inputs>-<selection>-run` prefix, so a warm entry saved later replaces a
  # cold one in every restore after it; the key never matches exactly, so
  # `cache-hit` is never true. The selection is which checks this job runs
  # (dist/deps-selection.sh), so a light `--check` job never seeds the entry a
  # full run treats as its own. dist/save-decision.sh decides whether a run
  # saves, and why that bounds the entries to about one per set of inputs and
  # selection (#171). Then come the same inputs under any selection, and the
  # bare `$prefix`, the fallback across inputs and the only key under which an
  # entry from before this scheme is still restored.
  selection="$(bash "$here/deps-selection.sh")"
  warm="${prefix}${digest}-${selection}-run"
  out "deps-key=${warm}${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}"
  out "deps-warm-prefix=${warm}"
  # `cache.save-dependencies`: dist/save-decision.sh applies it.
  out "deps-save=$(printf '%s' "$spec" | jq -r '.["save-dependencies"]')"
  out_lines deps-restore-keys "${warm}
${prefix}${digest}-
${prefix}"
fi
