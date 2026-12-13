#!/usr/bin/env bash
# Run vibe-check with `--format github`: annotations on stdout, the job summary
# written by the binary itself to GITHUB_STEP_SUMMARY.
# NOT -e: the exit code is the product here.
set -uo pipefail

cd "$GITHUB_WORKSPACE" || exit 1

# Split on whitespace, deliberately without shell quoting: the input is data,
# and nothing in it is ever evaluated. `-d ''` reads to the end of the input
# rather than its first line, so a multi-line YAML `|` value keeps every line;
# read's non-zero status at end of input is expected and ignored.
extra=()
if [ -n "${INPUT_ARGS:-}" ]; then
  read -r -d '' -a extra <<<"$INPUT_ARGS"
fi

# rust.coverage writes an lcov report to `target/lcov.info` in each Rust scope
# it runs in (COVERAGE_LCOV in crates/vibe-check-core/src/catalogue.rs). A
# scope is a directory holding a tracked Cargo.toml. Any report already there
# came from an earlier run, restored with the dependency cache's `target`, so
# it is removed first: what exists after the run was written by this one, and
# a check served from the result cache publishes no report.
lcov_candidates=()
while IFS= read -r -d '' manifest; do
  report="target/lcov.info"
  scope="$(dirname "$manifest")"
  [ "$scope" = . ] || report="${scope}/${report}"
  [ "$REPO_DIR" = . ] || report="${REPO_DIR}/${report}"
  lcov_candidates+=("$report")
done < <(git -C "$REPO_DIR" ls-files -z -- 'Cargo.toml' '*/Cargo.toml')
for report in ${lcov_candidates[@]+"${lcov_candidates[@]}"}; do
  rm -f -- "$report"
done

# `${extra[@]+...}` rather than `"${extra[@]}"`, which bash 3.2 (macOS) treats
# as unbound under `set -u` when the array is empty.
"$VIBE_CHECK_BIN" -C "$REPO_DIR" run --format github ${extra[@]+"${extra[@]}"}
code=$?

# Published before the case below, on every path where a code exists, so a
# later step can tell a blocking check (1) from a configuration error (2).
echo "exit-code=${code}" >> "$GITHUB_OUTPUT"

# Every report this run wrote, one path per line relative to the workspace, as
# actions/upload-artifact's `path` takes them; empty when none was written.
reports=""
for report in ${lcov_candidates[@]+"${lcov_candidates[@]}"}; do
  if [ -f "$report" ]; then
    reports+="${report}"$'\n'
  fi
done
delim="EOF_$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
printf 'coverage-lcov<<%s\n%s%s\n' "$delim" "$reports" "$delim" >> "$GITHUB_OUTPUT"

# The table is crates/vibe-check-cli/src/exit.rs.
case "$code" in
  0) ;;
  1) echo "::error::vibe-check: a check failed or could not run (exit 1); see the annotations and the job summary" ;;
  101) echo "::error::vibe-check came apart before it started (exit 101)" ;;
  2) echo "::error::vibe-check rejected its configuration or command line (exit 2); check vibe-check.toml and the action's args" ;;
  *) echo "::error::vibe-check exited ${code}, which its documented table does not describe" ;;
esac
exit "$code"
