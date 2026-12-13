#!/usr/bin/env bash
# Print the selection part of the dependency cache key: which checks this job
# runs, read from the action's `args` (#171).
#
# A job split by `args: --check …` (by hand, or from `plan --format
# github-matrix`) builds only what its checks need: `rust.fmt` builds nothing.
# If the key named only the inputs, such a light job could save the first
# entry for them, and every full run after it would restore that entry, find
# it already matches its inputs, and never save a warm one. Keying on the
# selection too gives each selection its own entry, so a light job's entry is
# never mistaken for a full one's.
#
# `all` when no `--check` is given; otherwise a short hash of the `--check`
# values, sorted and de-duplicated, so their order and repetition do not
# matter. `rust` and `rust.fmt rust.clippy …` are different selections even
# where they plan the same checks: that costs one more entry, never a wrong
# restore. The args are split on whitespace exactly as dist/run.sh splits them,
# and nothing in them is evaluated.
#
# Input: INPUT_ARGS, through the environment. Output: the token, on stdout.
set -euo pipefail

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1; else shasum -a 256 | cut -d' ' -f1; fi
}

args=()
if [ -n "${INPUT_ARGS:-}" ]; then
  read -r -d '' -a args <<<"$INPUT_ARGS" || true
fi

checks=()
value=false
for arg in ${args[@]+"${args[@]}"}; do
  if [ "$value" = true ]; then
    checks+=("$arg")
    value=false
    continue
  fi
  case "$arg" in
    --check) value=true ;;
    --check=*) checks+=("${arg#--check=}") ;;
  esac
done

if [ "${#checks[@]}" -eq 0 ]; then
  echo all
else
  printf '%s\n' "${checks[@]}" | LC_ALL=C sort -u | sha256 | cut -c1-8
fi
