#!/usr/bin/env bash
# Installs the native build dependencies of the Linux workspace on a Debian
# or Ubuntu CI runner: the recorder's capture (cpal's PipeWire and ALSA
# hosts, and rtkit over D-Bus) needs the PipeWire, ALSA and D-Bus headers,
# pkg-config, and libclang for bindgen. See the `capture` module's docs in
# nota-recorder.
#
# A runner's package index is sometimes incomplete just after `apt-get
# update`: the install then reports "Unable to locate package" for packages
# the archive has. Only that error is retried, after refreshing the index, up
# to `attempts` times in all; every other install error fails at once.
# scripts/install-linux-build-deps.test.sh runs both paths against stand-ins.
set -euo pipefail

packages=(libpipewire-0.3-dev libspa-0.2-dev libasound2-dev libdbus-1-dev libclang-dev pkg-config)
attempts=3
delay=15

log=$(mktemp)
trap 'rm -f "$log"' EXIT

for ((attempt = 1; ; attempt++)); do
  sudo apt-get update -qq
  status=0
  # In the C locale, so the message below is matched in English.
  sudo env LC_ALL=C apt-get install -y -qq --no-install-recommends "${packages[@]}" 2>&1 | tee "$log" || status=$?
  if ((status == 0)); then
    exit 0
  fi
  missing=$(sed -n 's/^E: Unable to locate package \(.*\)$/\1/p' "$log" | sort -u | paste -sd ' ' -)
  if [[ -z $missing ]]; then
    echo "install-linux-build-deps.sh: apt-get install failed (exit $status)" >&2
    exit "$status"
  fi
  if ((attempt >= attempts)); then
    echo "install-linux-build-deps.sh: apt-get could not locate after $attempts attempts: $missing" >&2
    exit 1
  fi
  echo "install-linux-build-deps.sh: apt-get could not locate $missing; refreshing the index and retrying ($attempt of $attempts)" >&2
  sleep "$delay"
done
