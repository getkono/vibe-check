#!/usr/bin/env bash
# Table test for dist/deps-selection.sh: the selection part of the dependency
# cache key (#171). Hermetic: it only runs the script with set arguments.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
status=0

selection() {
  env -i PATH="$PATH" INPUT_ARGS="$1" bash "$root/dist/deps-selection.sh"
}

# same NAME A B: the two args select the same checks.
same() {
  local a b
  a="$(selection "$2")"
  b="$(selection "$3")"
  if [ "$a" != "$b" ]; then
    echo "test-deps-selection: $1: '$2' gave ${a} but '$3' gave ${b}" >&2
    status=1
  fi
}

# differ NAME A B: the two args select different checks.
differ() {
  local a b
  a="$(selection "$2")"
  b="$(selection "$3")"
  if [ "$a" = "$b" ]; then
    echo "test-deps-selection: $1: '$2' and '$3' both gave ${a}" >&2
    status=1
  fi
}

got="$(selection "")"
if [ "$got" != all ]; then
  echo "test-deps-selection: no args gave '${got}', wanted 'all'" >&2
  status=1
fi
got="$(selection "--check rust.fmt")"
if ! [[ "$got" =~ ^[0-9a-f]{8}$ ]]; then
  echo "test-deps-selection: a selection gave '${got}', wanted 8 hex digits" >&2
  status=1
fi

same "arguments other than --check" "" "--base origin/main --jobs 2"
same "the two spellings of --check" "--check rust.fmt" "--check=rust.fmt"
same "order" "--check rust.fmt --check rust.clippy" "--check rust.clippy --check rust.fmt"
same "repetition" "--check rust.fmt --check rust.fmt" "--check rust.fmt"
same "other arguments around --check" "--check rust.fmt" "--base origin/main --check rust.fmt"
same "a multi-line value" "--check rust.fmt
--check rust.clippy" "--check rust.clippy --check rust.fmt"
differ "a light job and a full run" "--check rust.fmt" ""
differ "two different checks" "--check rust.fmt" "--check rust.test"
differ "a subset" "--check rust.fmt" "--check rust.fmt --check rust.test"

exit "$status"
