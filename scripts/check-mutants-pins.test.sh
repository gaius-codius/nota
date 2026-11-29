#!/usr/bin/env bash
# Tests check-mutants-pins.sh on a small workspace, with a stand-in cargo
# that lists fixed mutants: pins on the off-Linux functions pass, a pin whose
# line matches nothing fails and names it, and a pin on a function Linux
# builds (the twin, one left out only by a feature, one with an off-Linux
# block in its body) fails and names the mutant it would exclude.
#
# Requires: bash, jq, python3 (3.11+).
set -euo pipefail

check=$(CDPATH='' cd -- "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-mutants-pins.sh
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

# The workspace: one file with a Linux `now` and an off-Linux twin, a
# function left out only by a feature, and a Linux function with an
# off-Linux block in its body.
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

/// Not the fake's; the fake is `#[cfg(not(unix))]`'s too.
#[cfg(not(feature = "fake"))]
fn real() -> u64 {
    3
}

/// Linux's, with a part for elsewhere.
fn mixed() -> u64 {
    #[cfg(not(target_os = "linux"))]
    {}
    4
}
EOF

# The stand-in cargo: `cargo mutants --list --json --no-config --re RE`
# prints the mutants below whose name RE matches, plus a field-deletion
# mutant that matches nothing, as cargo-mutants 27.1.0 lists whatever --re
# says. `loose` is outside any function, so it has none.
cat >"$dir/bin/cargo" <<'EOF'
#!/usr/bin/env python3
import json, re, sys
args = sys.argv[1:]
if args[:4] != ["mutants", "--list", "--json", "--no-config"] or args[4] != "--re":
    sys.exit(f"stand-in cargo: unexpected arguments {args}")
def mutant(fn_line, line, fn, genre="FnValue"):
    name = f"crates/a/src/lib.rs:{line}:5: replace {fn} -> u64 with 0"
    function = None if fn_line is None else {"span": {"start": {"line": fn_line}}}
    return {"file": "crates/a/src/lib.rs", "genre": genre, "name": name,
            "function": function, "span": {"start": {"line": line}}}
mutants = [mutant(3, 6, "now"), mutant(9, 12, "now"), mutant(15, 18, "real"),
           mutant(21, 25, "mixed"), mutant(None, 27, "loose")]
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

linux_built="which isn't in a function built only off Linux"
expect pass "a pin on the off-Linux twin" '"a/src/lib\\.rs:12:5: replace now -> "' \
  "all 1 line-pinned exclusions"
expect fail "a pin that drifted" '"a/src/lib\\.rs:13:5: replace now -> "' \
  'a/src/lib\.rs:13:5: replace now ->  matches no mutant'
expect fail "a pin on the Linux twin" '"a/src/lib\\.rs:6:5: replace now -> "' \
  "matches crates/a/src/lib.rs:6:5: replace now -> u64 with 0, $linux_built"
# Its doc comment names an off-Linux cfg, and its own cfg only a feature.
expect fail "a pin on a function left out only by a feature" '"a/src/lib\\.rs:18:5: replace real -> "' \
  "matches crates/a/src/lib.rs:18:5: replace real -> u64 with 0, $linux_built"
# The off-Linux cfg is in the body, after the `fn` line.
expect fail "a pin below an off-Linux block in a Linux body" '"a/src/lib\\.rs:25:5: replace mixed -> "' \
  "matches crates/a/src/lib.rs:25:5: replace mixed -> u64 with 0, $linux_built"
expect fail "a pin on a mutant outside any function" '"a/src/lib\\.rs:27:5: replace loose -> "' \
  "matches crates/a/src/lib.rs:27:5: replace loose -> u64 with 0, $linux_built"
# An entry over two lines (a TOML multi-line string and a free-spacing
# regex) is one pin.
expect pass "a pin over two lines" '"""(?x) a/src/lib\\.rs:12:5:
  [ ]replace[ ]now[ ]->[ ]"""' \
  "all 1 line-pinned exclusions"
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
