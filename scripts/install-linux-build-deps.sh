#!/usr/bin/env bash
# Installs the native build dependencies of the Linux workspace on a Debian
# or Ubuntu CI runner: the recorder's capture (cpal's PipeWire and ALSA
# hosts, and rtkit over D-Bus) needs the PipeWire, ALSA and D-Bus headers,
# pkg-config, and libclang for bindgen. See the `capture` module's docs in
# nota-recorder.
#
# A runner's package index has sometimes been incomplete after an `apt-get
# update` that succeeded: the install then reported "Unable to locate
# package" for every package, while other jobs in the same run installed
# them. So an install whose only errors are packages apt can't locate is
# retried after refreshing the index, up to `attempts` times in all, and the
# refresh shows its output. Any other install error fails at once with apt's
# status. scripts/install-linux-build-deps.test.sh runs these paths against
# stand-ins.
set -euo pipefail

packages=(libpipewire-0.3-dev libspa-0.2-dev libasound2-dev libdbus-1-dev libclang-dev pkg-config)
attempts=3
delay=15

log=$(mktemp)
trap 'rm -f "$log"' EXIT

update_args=(-qq)
for ((attempt = 1; ; attempt++)); do
  # The guarded form keeps bash 3.2 happy with an empty array under set -u.
  sudo apt-get update ${update_args[@]+"${update_args[@]}"}
  status=0
  # In the C locale, so the messages below are matched in English.
  sudo env LC_ALL=C apt-get install -y -qq --no-install-recommends "${packages[@]}" 2>&1 | tee "$log" || status=$?
  if ((status == 0)); then
    exit 0
  fi
  missing=$(sed -n 's/^E: Unable to locate package \(.*\)$/\1/p' "$log" | sort -u | paste -sd ' ' -)
  # apt follows "Unable to locate" with these two for a name holding a dot
  # (libpipewire-0.3-dev); any other error line means a different failure.
  other=$(grep '^E: ' "$log" | grep -v -e '^E: Unable to locate package ' \
    -e "^E: Couldn't find any package by glob " -e "^E: Couldn't find any package by regex " || true)
  if [[ -z $missing || -n $other ]]; then
    echo "install-linux-build-deps.sh: apt-get install failed (exit $status)" >&2
    exit "$status"
  fi
  if ((attempt >= attempts)); then
    echo "install-linux-build-deps.sh: apt-get could not locate after $attempts attempts: $missing" >&2
    exit "$status"
  fi
  echo "install-linux-build-deps.sh: apt-get could not locate $missing; refreshing the index and retrying ($attempt of $attempts)" >&2
  sleep "$delay"
  update_args=()
done
