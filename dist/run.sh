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

# `${extra[@]+...}` rather than `"${extra[@]}"`, which bash 3.2 (macOS) treats
# as unbound under `set -u` when the array is empty.
"$VIBE_CHECK_BIN" -C "$REPO_DIR" run --format github ${extra[@]+"${extra[@]}"}
code=$?

# Published before the case below, on every path where a code exists, so a
# later step can tell a blocking check (1) from a configuration error (2).
echo "exit-code=${code}" >> "$GITHUB_OUTPUT"

# The table is crates/vibe-check-cli/src/exit.rs.
case "$code" in
  0) ;;
  1) echo "::error::vibe-check: a check failed or could not run (exit 1); see the annotations and the job summary" ;;
  101) echo "::error::vibe-check came apart before it started (exit 101)" ;;
  2) echo "::error::vibe-check rejected its configuration or command line (exit 2); check vibe-check.toml and the action's args" ;;
  *) echo "::error::vibe-check exited ${code}, which its documented table does not describe" ;;
esac
exit "$code"
