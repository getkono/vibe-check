#!/usr/bin/env bash
# Table test for dist/run.sh's lcov handling (#225): stale `target/lcov.info`
# files are removed before the run, and the reports the run wrote are published
# as the multi-line `coverage-lcov` output. Hermetic: each case is a scratch git
# repository and a fake vibe-check binary, which writes the reports it is told
# to and records any stale report it can still see.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
status=0

fake="$scratch/fake-vibe-check"
cat >"$fake" <<'FAKE'
#!/usr/bin/env bash
for report in $FAKE_STALE; do
  if [ -e "$report" ]; then echo "$report" >>"$FAKE_SEEN"; fi
done
for report in $FAKE_WRITES; do
  mkdir -p "$(dirname "$report")"
  echo "TN:" >"$report"
done
exit "$FAKE_CODE"
FAKE
chmod +x "$fake"

# case NAME REPO_DIR TRACKED STALE WRITES WANT
#   TRACKED: Cargo.toml paths under REPO_DIR that git tracks.
#   STALE:   reports (workspace-relative) present before the run.
#   WRITES:  reports (workspace-relative) the run writes.
#   WANT:    the expected `coverage-lcov` value, one path per line.
case_() {
  local name="$1" repo_dir="$2" tracked="$3" stale="$4" writes="$5" want="$6"
  local ws="$scratch/$name" manifest report
  mkdir -p "$ws/$repo_dir"
  git -C "$ws/$repo_dir" init -q
  for manifest in $tracked; do
    mkdir -p "$(dirname "$ws/$repo_dir/$manifest")"
    : >"$ws/$repo_dir/$manifest"
    git -C "$ws/$repo_dir" add -- "$manifest"
  done
  # An untracked manifest is not a scope: its report is never published.
  mkdir -p "$ws/$repo_dir/untracked/target"
  : >"$ws/$repo_dir/untracked/Cargo.toml"
  echo "TN:" >"$ws/$repo_dir/untracked/target/lcov.info"
  for report in $stale; do
    mkdir -p "$(dirname "$ws/$report")"
    echo "stale" >"$ws/$report"
  done
  : >"$ws/output"
  : >"$ws/seen"

  local code=0
  env -i PATH="$PATH" GITHUB_WORKSPACE="$ws" GITHUB_OUTPUT="$ws/output" \
    REPO_DIR="$repo_dir" VIBE_CHECK_BIN="$fake" INPUT_ARGS="" \
    FAKE_STALE="$stale" FAKE_WRITES="$writes" FAKE_SEEN="$ws/seen" FAKE_CODE=1 \
    bash "$root/dist/run.sh" >/dev/null || code=$?

  if [ "$code" != 1 ]; then
    echo "test-run-lcov: $name: run.sh exited ${code}, wanted the binary's 1" >&2
    status=1
  fi
  if ! grep -qx 'exit-code=1' "$ws/output"; then
    echo "test-run-lcov: $name: no exit-code=1 output" >&2
    status=1
  fi
  if [ -s "$ws/seen" ]; then
    echo "test-run-lcov: $name: the run saw stale reports: $(tr '\n' ' ' <"$ws/seen")" >&2
    status=1
  fi
  # The value between `coverage-lcov<<DELIM` and the line holding only DELIM.
  local got
  got="$(awk '
    delim == "" && /^coverage-lcov<</ { delim = substr($0, 16); next }
    delim != "" && $0 == delim { exit }
    delim != "" { print }
  ' "$ws/output")"
  if [ "$got" != "$want" ]; then
    echo "test-run-lcov: $name: coverage-lcov was '${got}', wanted '${want}'" >&2
    status=1
  fi
}

nl=$'\n'
case_ root-stale-none-written . "Cargo.toml" "target/lcov.info" "" ""
case_ root-written . "Cargo.toml" "target/lcov.info" "target/lcov.info" "target/lcov.info"
case_ nested-scope . "sub/a/Cargo.toml" "" "sub/a/target/lcov.info" "sub/a/target/lcov.info"
case_ every-scope . "Cargo.toml sub/a/Cargo.toml" "target/lcov.info sub/a/target/lcov.info" \
  "target/lcov.info sub/a/target/lcov.info" "target/lcov.info${nl}sub/a/target/lcov.info"
case_ repo-dir proj "Cargo.toml sub/Cargo.toml" "proj/sub/target/lcov.info" \
  "proj/target/lcov.info" "proj/target/lcov.info"
case_ no-rust . "" "" "" ""

exit "$status"
