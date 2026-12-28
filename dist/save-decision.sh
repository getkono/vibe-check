#!/usr/bin/env bash
# Decide whether this run saves the dependency cache, and print why (#171).
#
# The dependency cache is saved under a run-scoped key,
# `<inputs>-<selection>-run<id>-<n>`, where the selection is which checks the
# job runs (dist/deps-selection.sh), and restored by the prefix
# `<inputs>-<selection>-run` before any older fallback. So a later save always
# wins the next restore, a cold entry is replaceable, and a light `--check`
# job's entry never counts as a full run's. The cost of a run-scoped key is one
# cache entry per save against the repository's 10 GB budget, so this saves
# only when the entry would be new and worth having:
#
# - the binary ran and exited 0 or 1: never on 2 (a rejected configuration
#   ran nothing), and never when it did not run at all;
# - the report counted no check in ERROR: a check that could not run built
#   nothing, and its near-empty directories would be restored by every later
#   run;
# - at least one check executed a tool: a run served wholly from the result
#   cache built nothing either;
# - the restore did not already match this run's own inputs and selection
#   (the `<inputs>-<selection>-run` prefix): such an entry was saved by a run
#   of the same checks that passed every rule above, so saving again would
#   only spend budget on a duplicate.
#
# - `cache.save-dependencies` allows this ref: `always`, or `default-branch`
#   on the default branch itself. A pull request's entry is one that only it
#   can restore, so a repository short of budget may keep only the default
#   branch's.
#
# Anything missing or unreadable is "do not save": a cache entry is never
# written on a guess. That costs a cold next run, never a poisoned one. The
# decision does not change the job's result, so this script always exits 0.
#
# Inputs, all through the environment:
#   DEPS_PATHS         the paths prepare.sh resolved; empty means no deps cache.
#   EXIT_CODE          the binary's exit code, empty when it never ran.
#   ERRORED, EXECUTED  the counts the binary appended to GITHUB_OUTPUT.
#   MATCHED_KEY        the key the restore matched, empty on a miss.
#   SAVE_POLICY        `cache.save-dependencies`, from the cache spec.
#   REF                the ref this run is on (`refs/heads/master`).
#   DEFAULT_BRANCH     the repository's default branch (`master`).
#   WARM_PREFIX        the `<inputs>-<selection>-run` prefix prepare.sh resolved.
# Output: `deps=true` or `deps=false` in GITHUB_OUTPUT.
set -uo pipefail

decide() {
  if [ -z "${DEPS_PATHS:-}" ]; then
    echo "no dependency cache is configured"
    return 1
  fi
  case "${SAVE_POLICY:-}" in
    always) ;;
    default-branch)
      if [ -z "${DEFAULT_BRANCH:-}" ]; then
        echo "cache.save-dependencies is default-branch, and the event names no default branch"
        return 1
      fi
      if [ "${REF:-}" != "refs/heads/${DEFAULT_BRANCH}" ]; then
        echo "cache.save-dependencies is default-branch, and this run is on ${REF:-no ref}, not ${DEFAULT_BRANCH}"
        return 1
      fi
      ;;
    *)
      echo "the cache spec named no readable save policy ('${SAVE_POLICY:-}')"
      return 1
      ;;
  esac
  case "${EXIT_CODE:-}" in
    0 | 1) ;;
    '')
      echo "vibe-check never ran"
      return 1
      ;;
    *)
      echo "vibe-check exited ${EXIT_CODE}, so its checks did not run"
      return 1
      ;;
  esac
  case "${ERRORED:-}" in
    0) ;;
    '' | *[!0-9]*)
      echo "the run reported no readable errored count ('${ERRORED:-}')"
      return 1
      ;;
    *)
      echo "${ERRORED} check(s) could not run, so what they would have built is missing"
      return 1
      ;;
  esac
  case "${EXECUTED:-}" in
    '' | *[!0-9]*)
      echo "the run reported no readable executed count ('${EXECUTED:-}')"
      return 1
      ;;
    0)
      echo "every check was served from the result cache, so nothing was built"
      return 1
      ;;
  esac
  if [ -z "${WARM_PREFIX:-}" ]; then
    echo "no run-scoped key prefix was resolved"
    return 1
  fi
  case "${MATCHED_KEY:-}" in
    "${WARM_PREFIX}"*)
      echo "the restored entry ${MATCHED_KEY} already holds a clean run of these checks with these inputs"
      return 1
      ;;
  esac
  echo "a clean run with no entry for its inputs yet${MATCHED_KEY:+ (restored ${MATCHED_KEY})}"
  return 0
}

if reason="$(decide)"; then
  save=true
  echo "Saving the dependency cache: ${reason}."
else
  save=false
  echo "Not saving the dependency cache: ${reason}."
fi
echo "deps=${save}" >> "$GITHUB_OUTPUT"
