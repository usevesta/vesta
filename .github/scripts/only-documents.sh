#!/usr/bin/env bash
# Whether a pull request changes only documents, so that every CI job can
# pass at once without building anything. Sets the step's output `code`:
# `true` runs every check, `false` means only documents changed.
#
# Documents are everything under `docs/` and every `*.md` file, except a
# document that a file of code names in quotes: `include_str!("…/x.md")`,
# `readFileSync('…/x.md')`, `import … from './x.md?raw'`. Today that is
# `docs/architecture/capabilities.md`, whose examples vesta-core's tests
# check (`crates/vesta-core/tests/doc_examples.rs`).
#
# A push to main, an empty change, or anything this script cannot tell
# runs every check.
set -euo pipefail

answer() {
  echo "code=$1" >>"${GITHUB_OUTPUT:-/dev/stdout}"
  exit 0
}

[ "${GITHUB_EVENT_NAME:-}" = pull_request ] || answer true

# The checkout is GitHub's merge of the pull request into its base (fetched
# with its parents), so the first parent is the base and this diff is
# exactly what merging would change. No renames: a file moved into docs/
# is also a file gone from where it was.
changed=$(git diff --no-renames --name-only HEAD^1 HEAD) || answer true
[ -n "$changed" ] || answer true

while IFS= read -r path; do
  case "$path" in
    docs/* | *.md) ;;
    *) answer true ;;
  esac
  name=$(basename "$path")
  if git grep -q -F -e "$name\"" -e "$name'" -e "$name?raw" -- . ':(exclude)docs/**' ':(exclude)*.md'; then
    echo "::notice::$path is read by code: every check runs."
    answer true
  fi
done <<<"$changed"

echo "::notice::Only documents changed: nothing to build or test."
answer false
