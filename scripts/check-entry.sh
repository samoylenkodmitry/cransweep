#!/usr/bin/env bash
# Checks that the menu entry of a Linux archive starts the program from ~/.local/bin, also when that
# folder is not in PATH. A script takes the place of the program, so no window opens.
#
# Usage: scripts/check-entry.sh <archive>
# The script needs desktop-file-validate and gio.
set -euo pipefail

home="$(mktemp -d)"
trap 'rm -rf "$home"' EXIT
mkdir "$home/.local"
tar -xzf "$1" --strip-components=1 -C "$home/.local"
entry="$home/.local/share/applications/dev.cranpose.cransweep.desktop"
desktop-file-validate "$entry"

test -x "$home/.local/bin/cransweep"
printf '#!/bin/sh\necho "$0" > "$HOME/started"\n' > "$home/.local/bin/cransweep"
env HOME="$home" PATH=/usr/bin:/bin gio launch "$entry"
for _ in $(seq 50); do
  [[ -s "$home/started" ]] && break
  sleep 0.1
done
[[ "$(cat "$home/started")" == "$home/.local/bin/cransweep" ]]
echo "The menu entry starts the program"
