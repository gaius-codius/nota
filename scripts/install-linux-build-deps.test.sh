#!/usr/bin/env bash
# Tests install-linux-build-deps.sh against stand-ins for sudo, apt-get and
# sleep, so CI shows its retry path without touching the runner's packages.
set -euo pipefail

script=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/install-linux-build-deps.sh
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

mkdir "$dir/bin"
cat >"$dir/bin/sudo" <<'EOF'
#!/usr/bin/env bash
exec "$@"
EOF
cat >"$dir/bin/sleep" <<'EOF'
#!/usr/bin/env bash
echo "sleep $*" >>"$STUB_DIR/calls"
EOF
# apt-get logs each call; the Nth install plays line N of $STUB_DIR/installs
# (ok, missing, mixed or broken), and the last line repeats once they run out.
cat >"$dir/bin/apt-get" <<'EOF'
#!/usr/bin/env bash
case $1 in
  update) echo "apt-get $*" >>"$STUB_DIR/calls" ;;
  *) echo "apt-get $1" >>"$STUB_DIR/calls" ;;
esac
case $1 in
  update) [[ ! -e $STUB_DIR/update-fails ]] || exit 100 ;;
  install)
    # The script matches apt's English message, so it must ask for it.
    [[ ${LC_ALL-} == C ]] || { echo "LC_ALL is '${LC_ALL-}', not C" >&2; exit 99; }
    n=$(grep -c '^apt-get install' "$STUB_DIR/calls")
    outcome=$(sed -n "${n}p" "$STUB_DIR/installs")
    [[ -n $outcome ]] || outcome=$(tail -n 1 "$STUB_DIR/installs")
    case $outcome in
      ok) echo "Setting up pkg-config" ;;
      missing)
        # As apt prints them, with the two extra lines for a dotted name.
        echo "E: Unable to locate package libpipewire-0.3-dev" >&2
        echo "E: Couldn't find any package by glob 'libpipewire-0.3-dev'" >&2
        echo "E: Couldn't find any package by regex 'libpipewire-0.3-dev'" >&2
        echo "E: Unable to locate package libclang-dev" >&2
        exit 100 ;;
      mixed)
        echo "E: Unable to locate package libclang-dev" >&2
        echo "E: Package 'libasound2-dev' has no installation candidate" >&2
        exit 100 ;;
      broken)
        echo "E: Sub-process /usr/bin/dpkg returned an error code (1)" >&2
        exit 100 ;;
    esac ;;
esac
EOF
chmod +x "$dir/bin/"*

status=0
fail() {
  echo "install-linux-build-deps.sh, $case: $*" >&2
  status=1
}

# run CASE EXIT CALLS INSTALLS...: runs the script with apt-get installs
# playing INSTALLS, and checks its exit status and the calls it made (one per
# line, joined with commas).
run() {
  case=$1 want_exit=$2 want_calls=$3
  shift 3
  export STUB_DIR=$dir/$case
  mkdir "$STUB_DIR"
  printf '%s\n' "$@" >"$STUB_DIR/installs"
  : >"$STUB_DIR/calls"
  [[ $case != update-fails ]] || touch "$STUB_DIR/update-fails"
  got_exit=0
  env -u LC_ALL PATH="$dir/bin:$PATH" "$script" >"$STUB_DIR/out" 2>&1 || got_exit=$?
  [[ $got_exit == "$want_exit" ]] || fail "exit $got_exit, expected $want_exit"
  got_calls=$(paste -sd , "$STUB_DIR/calls")
  [[ $got_calls == "$want_calls" ]] || fail "calls $got_calls, expected $want_calls"
}

# out_has TEXT: the last run's output contains TEXT.
out_has() {
  grep -qF -- "$1" "$STUB_DIR/out" || fail "output lacks '$1': $(cat "$STUB_DIR/out")"
}

run ok 0 "apt-get update -qq,apt-get install" ok
# apt's own output still reaches the job's log.
out_has "Setting up pkg-config"

# A retry refreshes the index without -qq, so a broken refresh shows why.
run missing-once 0 "apt-get update -qq,apt-get install,sleep 15,apt-get update,apt-get install" missing ok
out_has "could not locate libclang-dev libpipewire-0.3-dev; refreshing the index and retrying (1 of 3)"
out_has "E: Unable to locate package libclang-dev"

run missing-twice 0 "apt-get update -qq,apt-get install,sleep 15,apt-get update,apt-get install,sleep 15,apt-get update,apt-get install" missing missing ok

run missing-always 100 "apt-get update -qq,apt-get install,sleep 15,apt-get update,apt-get install,sleep 15,apt-get update,apt-get install" missing
out_has "could not locate after 3 attempts: libclang-dev libpipewire-0.3-dev"

run broken 100 "apt-get update -qq,apt-get install" broken
out_has "apt-get install failed (exit 100)"
out_has "E: Sub-process /usr/bin/dpkg returned an error code (1)"

# A missing package beside another error is that other error: no retry.
run mixed 100 "apt-get update -qq,apt-get install" mixed
out_has "apt-get install failed (exit 100)"

# A missing package on the retry still counts, then another error stops it.
run missing-then-broken 100 "apt-get update -qq,apt-get install,sleep 15,apt-get update,apt-get install" missing broken

run update-fails 100 "apt-get update -qq" ok

exit "$status"
