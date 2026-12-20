#!/usr/bin/env bash
# Keep the preview separate from the installed player and its running sessions.
set -euo pipefail
script="$(readlink -f -- "${BASH_SOURCE[0]}")"
root="$(dirname -- "$(dirname -- "$script")")"
binary="$root/target/native-window/release/staramp"
graphics="$root/target/native-graphics-runtime/lib"
if [[ ! -x "$binary" || ! -d "$graphics" ]]; then
  echo "Build the native window and graphics runtime first. See docs/graphical/skin-progress.md." >&2
  exit 1
fi
plugins="$root/target/alsa-plugins/lib/alsa-lib"
if [[ -z "${ALSA_PLUGIN_DIR:-}" && -d "$plugins" ]]; then
  export ALSA_PLUGIN_DIR="$plugins"
fi
export LD_LIBRARY_PATH="$graphics${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$binary" native "$@"
