#!/usr/bin/env bash
# Tests check-mutants-pins.sh on a small workspace, with a stand-in cargo
# that lists fixed mutants: pins on the off-Linux functions pass, a pin whose
# line matches nothing fails and names it, and a pin on the Linux twin fails
# and names the mutant it would exclude.
#
# Requires: bash, jq, python3 (3.11+).
set -euo pipefail

check=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-mutants-pins.sh
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

# The workspace: one file with a Linux `now` and an off-Linux twin.
mkdir -p "$dir/ws/.cargo" "$dir/ws/crates/a/src" "$dir/bin"
cat >"$dir/ws/crates/a/src/lib.rs" <<'EOF'
//! A fixture.

/// Linux's.
#[cfg(target_os = "linux")]
fn now() -> u64 {
    1
}

/// Elsewhere's.
#[cfg(not(target_os = "linux"))]
fn now() -> u64 {
    2
}
EOF

# The stand-in cargo: `cargo mutants --list --json --no-config --re RE`
# prints the mutants below whose name RE matches, plus a field-deletion
# mutant that matches nothing, as cargo-mutants 27.1.0 lists whatever --re
# says.
cat >"$dir/bin/cargo" <<'EOF'
#!/usr/bin/env python3
import json, re, sys
args = sys.argv[1:]
if args[:4] != ["mutants", "--list", "--json", "--no-config"] or args[4] != "--re":
    sys.exit(f"stand-in cargo: unexpected arguments {args}")
def mutant(fn_line, line, fn, genre="FnValue"):
    name = f"crates/a/src/lib.rs:{line}:5: replace {fn} -> u64 with 0"
    return {"file": "crates/a/src/lib.rs", "genre": genre, "name": name,
            "function": {"span": {"start": {"line": fn_line}}},
            "span": {"start": {"line": line}}}
mutants = [mutant(3, 6, "now"), mutant(9, 12, "now")]
listed = [m for m in mutants if re.search(args[5], m["name"])]
listed.append(mutant(3, 6, "elsewhere", genre="StructField"))
print(json.dumps(listed))
EOF
chmod +x "$dir/bin/cargo"

status=0
# expect pass|fail|usage NAME PIN [TEXT...]: runs the check on a config with
# PIN (a TOML string) as its one pinned exclusion; each TEXT must be in what
# it printed.
expect() {
  local want=$1 name=$2 pin=$3 got out rc=0
  shift 3
  printf 'exclude_re = [\n  "replace unpinned -> ",\n  %s,\n]\n' "$pin" >"$dir/ws/.cargo/mutants.toml"
  out=$(PATH="$dir/bin:$PATH" "$check" "$dir/ws/.cargo/mutants.toml" 2>&1) || rc=$?
  case $rc in
    0) got=pass ;;
    1) got=fail ;;
    2) got=usage ;;
    *) got="status $rc" ;;
  esac
  if [[ $got != "$want" ]]; then
    echo "check-mutants-pins.sh on $name: expected $want, got $got:" >&2
    echo "$out" >&2
    status=1
    return
  fi
  for t in "$@"; do
    if ! grep -qF -- "$t" <<<"$out"; then
      echo "check-mutants-pins.sh on $name: output doesn't name '$t':" >&2
      echo "$out" >&2
      status=1
    fi
  done
}

expect pass "a pin on the off-Linux twin" '"a/src/lib\\.rs:12:5: replace now -> "' \
  "all 1 line-pinned exclusions"
expect fail "a pin that drifted" '"a/src/lib\\.rs:13:5: replace now -> "' \
  'a/src/lib\.rs:13:5: replace now ->  matches no mutant'
expect fail "a pin on the Linux twin" '"a/src/lib\\.rs:6:5: replace now -> "' \
  "matches crates/a/src/lib.rs:6:5: replace now -> u64 with 0, which isn't in a function under #[cfg(not(...))]"
expect pass "a config with no pins" '"replace other -> "' \
  "no line-pinned exclusions"

# A config that isn't TOML is a usage error.
echo 'exclude_re = [' >"$dir/ws/.cargo/mutants.toml"
rc=0
PATH="$dir/bin:$PATH" "$check" "$dir/ws/.cargo/mutants.toml" >/dev/null 2>&1 || rc=$?
if [[ $rc -ne 2 ]]; then
  echo "check-mutants-pins.sh on a broken config: expected status 2, got $rc" >&2
  status=1
fi

if [[ $status -eq 0 ]]; then
  echo "check-mutants-pins.test.sh: all cases pass"
fi
exit "$status"
