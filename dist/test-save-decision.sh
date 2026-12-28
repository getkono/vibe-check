#!/usr/bin/env bash
# Table test for dist/save-decision.sh: which runs save the dependency cache
# (#171). Hermetic: it runs the script against a temporary GITHUB_OUTPUT.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
status=0
inputs="vibe-check-deps-Linux-X64-mise2026.11.14-6881e9dd7074145d"
prefix="${inputs}-all-run"

# expect WANT NAME VAR=VALUE...: run the decision with exactly these inputs.
expect() {
  local want="$1" name="$2" got
  shift 2
  : >"$work/output"
  env -i PATH="$PATH" GITHUB_OUTPUT="$work/output" "$@" \
    bash "$root/dist/save-decision.sh" >"$work/log" 2>&1 || {
    echo "test-save-decision: ${name}: the script exited non-zero" >&2
    status=1
    return
  }
  got="$(cat "$work/output")"
  if [ "$got" != "deps=${want}" ]; then
    echo "test-save-decision: ${name}: wanted deps=${want}, got '${got}'" >&2
    cat "$work/log" >&2
    status=1
  fi
}

clean=(DEPS_PATHS=target SAVE_POLICY=always WARM_PREFIX="$prefix" EXIT_CODE=0 ERRORED=0 EXECUTED=3)

expect true "a clean run with a cold restore" "${clean[@]}"
expect true "a clean run that restored older inputs" "${clean[@]}" \
  MATCHED_KEY="vibe-check-deps-Linux-X64-mise2026.11.14-0000000000000000-all-run1-1"
expect true "a clean run that restored a legacy exact-key entry" "${clean[@]}" \
  MATCHED_KEY="${inputs}"
expect true "a clean run that restored an entry from before selections" "${clean[@]}" \
  MATCHED_KEY="${inputs}-run49068962016-1"
expect true "a blocking but runnable run" "${clean[@]}" EXIT_CODE=1
expect false "a restore that already matched these inputs and checks" "${clean[@]}" \
  MATCHED_KEY="${prefix}49068962016-1"
# A `--check rust.fmt` job saved first, building nothing: a full run that
# restores its entry still saves its own, and the light job skips only its own.
expect true "a full run that restored a light job's entry" "${clean[@]}" \
  MATCHED_KEY="${inputs}-1a2b3c4d-run49068962016-1"
expect false "a light job that restored its own entry" "${clean[@]}" \
  WARM_PREFIX="${inputs}-1a2b3c4d-run" MATCHED_KEY="${inputs}-1a2b3c4d-run49068962016-1"

# The trial on getkono/kynos: every check errored, the binary exited 1.
expect false "every check errored" "${clean[@]}" EXIT_CODE=1 ERRORED=7 EXECUTED=0
expect false "one check errored" "${clean[@]}" EXIT_CODE=1 ERRORED=1
expect false "a configuration error" "${clean[@]}" EXIT_CODE=2
expect false "a panic" "${clean[@]}" EXIT_CODE=101
expect false "the binary never ran" "${clean[@]}" EXIT_CODE=
expect false "no errored count" "${clean[@]}" ERRORED=
expect false "an unreadable errored count" "${clean[@]}" ERRORED=x
expect false "no executed count" "${clean[@]}" EXECUTED=
expect false "a run served from the result cache" "${clean[@]}" EXECUTED=0
expect false "no dependency cache" "${clean[@]}" DEPS_PATHS=
expect false "no run-scoped prefix" "${clean[@]}" WARM_PREFIX=

# `cache.save-dependencies = "default-branch"`.
main_only=("${clean[@]}" SAVE_POLICY=default-branch DEFAULT_BRANCH=main)
expect true "default-branch, on it" "${main_only[@]}" REF=refs/heads/main
expect false "default-branch, on a pull request" "${main_only[@]}" REF=refs/pull/7/merge
expect false "default-branch, on another branch" "${main_only[@]}" REF=refs/heads/feat/main
expect false "default-branch, on a tag of that name" "${main_only[@]}" REF=refs/tags/main
expect false "default-branch, in the merge queue" "${main_only[@]}" \
  REF=refs/heads/gh-readonly-queue/main/pr-7-abc
expect false "default-branch, with no ref" "${main_only[@]}"
expect false "default-branch, with no default branch named" "${main_only[@]}" \
  DEFAULT_BRANCH= REF=refs/heads/
expect false "default-branch, on it, after an error" "${main_only[@]}" \
  REF=refs/heads/main ERRORED=1
expect false "no save policy" "${clean[@]}" SAVE_POLICY=
expect false "an unknown save policy" "${clean[@]}" SAVE_POLICY=sometimes

exit "$status"
