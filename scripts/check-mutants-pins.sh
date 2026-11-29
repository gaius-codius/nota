#!/usr/bin/env bash
# Fails when a line-pinned exclusion in .cargo/mutants.toml has drifted off
# the function it was written for.
#
# A function built only off Linux has the same name and the same mutants as
# its Linux twin, so its exclusion names it by its line
# (`nota-core/src/clock\.rs:200:5: replace monotonic_now -> `). When code
# above it moves, the line no longer matches: the off-Linux mutants come back
# as missed, which no test on Linux can catch, or the pin lands on the Linux
# twin and quietly stops its mutants being tested. So each pin must match at
# least one mutant, and every mutant it matches must be in a function under a
# `#[cfg(not(...))]`, the off-Linux side.
#
# The matching is cargo-mutants' own (`--re`, the same regex engine and the
# same mutant names as `exclude_re`), on a listing that builds nothing.
#
# Usage: check-mutants-pins.sh [CONFIG]
#   CONFIG is <workspace>/.cargo/mutants.toml, the repo's by default; cargo
#   runs in its workspace.
#
# Requires: bash, jq, python3 (3.11+, for tomllib), cargo and cargo-mutants.
set -euo pipefail

config=${1:-$(dirname "${BASH_SOURCE[0]}")/../.cargo/mutants.toml}
if [[ $# -gt 1 ]]; then
  echo "usage: check-mutants-pins.sh [CONFIG]" >&2
  exit 2
fi
if [[ ! -r $config ]]; then
  echo "check-mutants-pins: can't read $config" >&2
  exit 2
fi
config=$(cd "$(dirname "$config")" && pwd)/$(basename "$config")
cd "$(dirname "$config")/.."

# The exclude_re entries that name a line (`file\.rs:LINE:COLUMN:`), one per
# line, as cargo-mutants reads them: tomllib undoes TOML's escapes.
if ! pins=$(python3 -I -c '
import re, sys, tomllib
with open(sys.argv[1], "rb") as f:
    entries = tomllib.load(f).get("exclude_re", [])
for entry in entries:
    if re.search(r"rs:[0-9]+:[0-9]+:", entry):
        print(entry)
' "$config"); then
  echo "check-mutants-pins: $config isn't a cargo-mutants config" >&2
  exit 2
fi
if [[ -z $pins ]]; then
  echo "check-mutants-pins: no line-pinned exclusions in $config"
  exit 0
fi

# off_linux FILE FN_START LINE: whether the function that starts at FN_START
# (its first attribute or doc line) and holds LINE carries a
# `#[cfg(not(...))]`, among the lines before its `fn`.
off_linux() {
  awk -v from="$2" -v to="$3" '
    NR < from || NR > to { next }
    /^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?(const[[:space:]]+)?fn[[:space:]]/ { exit }
    /#\[cfg\(not\(/ { found = 1; exit }
    END { exit !found }' "$1"
}

bad=0
count=0
while IFS= read -r pin; do
  count=$((count + 1))
  if ! listed=$(cargo mutants --list --json --no-config --re "$pin"); then
    echo "check-mutants-pins: cargo mutants couldn't list the mutants for $pin" >&2
    exit 2
  fi
  # cargo-mutants 27.1.0 lists every field-deletion (StructField) mutant
  # whatever --re says, even with a regex that matches nothing, so those
  # rows aren't matches. No pin names one: the pins are whole functions.
  if ! rows=$(jq -r '.[] | select(.genre != "StructField")
      | "\(.file)\t\(.function.span.start.line)\t\(.span.start.line)\t\(.name)"' <<<"$listed"); then
    echo "check-mutants-pins: cargo mutants' listing for $pin isn't its JSON" >&2
    exit 2
  fi
  if [[ -z $rows ]]; then
    echo "check-mutants-pins: $pin matches no mutant; move its line to where the function's body now starts" >&2
    bad=1
    continue
  fi
  while IFS=$'\t' read -r file start line name; do
    if ! off_linux "$file" "$start" "$line"; then
      echo "check-mutants-pins: $pin matches $name, which isn't in a function under #[cfg(not(...))], so it excludes a mutant Linux builds" >&2
      bad=1
    fi
  done <<<"$rows"
done <<<"$pins"

if [[ $bad -ne 0 ]]; then
  exit 1
fi
echo "check-mutants-pins: all $count line-pinned exclusions match only off-Linux mutants"
