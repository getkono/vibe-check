#!/usr/bin/env bash
# The executable half of the claims action.yml and the release chain make in
# prose.
#
# actionlint lints workflow files only: it has no mode for composite action
# metadata and rejects action.yml outright. So the action's own guarantees, and
# the agreements between the action and the release workflows, are asserted
# here.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
status=0
fail() { echo "lint-surface: $*" >&2; status=1; }

# 1. The input surface is exactly `config` and `args`. Configuration belongs in
#    vibe-check.toml; action.yml's header says why.
inputs="$(awk '/^inputs:/{f=1;next} /^[a-z]/{f=0} f && /^  [a-z][a-z-]*:/{gsub(/[ :]/,"");print}' action.yml)"
expected="config
args"
if [ "$inputs" != "$expected" ]; then
  fail "action.yml's inputs are not exactly config and args (found: $(echo "$inputs" | tr '\n' ' '))."
fi

# 2. Every `run:` in action.yml is one line running a script under dist/. That
#    keeps the logic shellcheck-able and keeps `${{ }}` out of every script
#    body: inputs reach the scripts through `env:` only.
runs=0
while IFS= read -r line; do
  runs=$((runs + 1))
  # The `$GITHUB_ACTION_PATH` in the pattern is literal text to match.
  # shellcheck disable=SC2016
  script="$(printf '%s\n' "$line" | sed -nE 's|^ +run: bash "\$GITHUB_ACTION_PATH/(dist/[a-z-]+\.sh)"$|\1|p')"
  if [ -z "$script" ]; then
    fail "action.yml has a run: that is not one dist/ script: ${line}"
  elif [ ! -f "$script" ]; then
    fail "action.yml runs ${script}, which does not exist."
  fi
done < <(grep -E '^ +run:' action.yml)
[ "$runs" -gt 0 ] || fail "action.yml has no run: step at all; this check would be vacuous."

# 3. Every `uses:` is pinned to a full commit SHA, or is a local path.
for file in action.yml .github/workflows/*.yml; do
  while IFS= read -r ref; do
    case "$ref" in
      ./*) ;;
      *@*)
        sha="${ref##*@}"
        grep -Eqx '[0-9a-f]{40}' <<<"$sha" || fail "${file}: ${ref} is not pinned to a commit SHA."
        ;;
      *) fail "${file}: ${ref} has no ref at all." ;;
    esac
  done < <(sed -nE 's/^ *(- )?uses: *([^ #]+).*$/\2/p' "$file")
done

# 4. The tag namespace dist/install.sh builds its download URL from, and the
#    draft release the release chain attaches assets to before publishing.
#    Any spacing around `=`: taplo aligns entries (.taplo.toml), so the padding
#    moves whenever a neighbouring key does.
grep -qxE 'git_tag_name[[:space:]]*=[[:space:]]*"v\{\{ version \}\}"' release-plz.toml ||
  fail "release-plz.toml's git_tag_name is not \"v{{ version }}\", which dist/install.sh downloads from."
grep -qE '^git_release_draft[[:space:]]*=[[:space:]]*true' release-plz.toml ||
  fail "release-plz.toml does not create draft releases; an immutable published release cannot take the binaries."

# 5. dist/install.sh verifies attestations signed by the release workflow, and
#    release-plz.yml calls that same workflow. A rename on either side breaks
#    every install, with nothing failing until a consumer's run.
signer="$(sed -nE 's|^SIGNER="\$\{REPO\}/(.*)"$|\1|p' dist/install.sh)"
if [ -z "$signer" ] || [ ! -f "$signer" ]; then
  fail "dist/install.sh's SIGNER names '${signer}', which is not a workflow in this repository."
elif ! grep -qF "uses: ./${signer}" .github/workflows/release-plz.yml; then
  fail "release-plz.yml does not call ${signer}, the workflow dist/install.sh trusts."
fi

# 6. The targets the release builds are the targets the action installs.
built="$(sed -nE 's/.*target: ([a-z0-9_-]+),.*/\1/p' .github/workflows/release-binaries.yml | sort)"
installed="$(sed -nE 's/^ +[A-Za-z]+\/[A-Z0-9]+\) target=([a-z0-9_-]+) ;;$/\1/p' dist/install.sh | sort)"
if [ -z "$built" ] || [ "$built" != "$installed" ]; then
  fail "release-binaries.yml builds [$(echo "$built" | tr '\n' ' ')] but dist/install.sh maps [$(echo "$installed" | tr '\n' ' ')]."
fi

# 7. Every `[[package]]` in release-plz.toml names a package that exists.
#
#    A name here that matches no package is a hard config error inside
#    release-plz, raised on master after the merge, and nothing else in
#    `mise run check` reads this file. Read from the manifests rather than from
#    `cargo metadata`, so this script needs no toolchain: `Cargo.toml` declares
#    `members = ["crates/*"]`, so every workspace package is exactly one
#    `crates/*/Cargo.toml`.
manifest_names="$(for manifest in crates/*/Cargo.toml; do
  awk -F'"' '
    /^\[package\]/ { p = 1; next }
    /^\[/          { p = 0 }
    p && $0 ~ /^name[[:space:]]*=/ { print $2; exit }
  ' "$manifest"
done)"
#    Counting sections and requiring a name from each, because a section the
#    awk reads nothing from would otherwise be a loop iteration that never
#    happens, and a silent pass.
package_sections="$(grep -c '^\[\[package\]\]' release-plz.toml || true)"
declared_names="$(awk -F'"' '
  /^\[\[package\]\]/ { p = 1; next }
  /^\[/                { p = 0 }
  p && $0 ~ /^name[[:space:]]*=/ { print $2 }
' release-plz.toml)"
declared_count="$(printf '%s' "$declared_names" | grep -c . || true)"
if [ -z "$manifest_names" ]; then
  fail "no package name could be read from any crates/*/Cargo.toml."
elif [ "$package_sections" -eq 0 ]; then
  fail "release-plz.toml declares no [[package]] section."
elif [ "$declared_count" -ne "$package_sections" ]; then
  fail "release-plz.toml has ${package_sections} [[package]] section(s) but ${declared_count} readable name(s); a section without a name is never checked."
else
  while read -r declared; do
    [ -n "$declared" ] || continue
    grep -qxF "$declared" <<<"$manifest_names" ||
      fail "release-plz.toml names package ${declared}, which no crates/*/Cargo.toml declares."
  done <<EOF
$declared_names
EOF
fi

# 8. The dependency cache is saved only when dist/save-decision.sh said so
#    (#171). A condition that read the exit code alone saved a near-empty
#    cache from a run whose every check errored.
deps_save_if="$(awk '
  /^    - name: Save the dependency cache$/ { f = 1; next }
  f && /^    - / { exit }
  f && /^      if:/ { sub(/^      if: */, ""); print; exit }
' action.yml)"
if [ "$deps_save_if" != "always() && steps.save.outputs.deps == 'true'" ]; then
  fail "action.yml's dependency cache save is not gated on dist/save-decision.sh (if: ${deps_save_if})."
fi

exit "$status"
