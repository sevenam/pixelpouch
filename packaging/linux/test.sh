#!/usr/bin/env bash
# Tries the packages in target/dist: checks them, installs the .deb (with sudo),
# and starts and quits the app from both. Meant for CI, as it leaves things
# behind. Needs desktop-file-utils, lintian, xvfb, dbus-x11 and xclip.
set -euo pipefail
# shellcheck source=../common.sh
source "$(dirname "$0")/../common.sh"

deb=$(ls "$DIST"/*.deb)
appimage=$(ls "$DIST"/*.AppImage)
home=$(mktemp -d)

# Starts "$@", waits until it answers, and has it quit.
try_out() {
  echo "Trying $1"
  [[ $("$@" --version) == "$APP_NAME $VERSION" ]]
  # shellcheck disable=SC2016
  timeout 120 env HOME="$home" XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" \
    XDG_RUNTIME_DIR="$home" APPIMAGE_EXTRACT_AND_RUN=1 xvfb-run -a dbus-run-session -- bash -c '
      "$@" & app=$!
      for _ in {1..60}; do
        [[ -S $XDG_RUNTIME_DIR/'"${APP_NAME,,}"'/instance.sock ]] && break
        sleep 0.5
      done
      sleep 5
      kill -0 $app || { echo "It stopped by itself."; exit 1; }
      "$@" --quit
      wait $app
    ' bash "$@"
  grep " starting " "$home/data/${APP_NAME,,}/logs/$APP_BIN.log"
}

# Has the terminal program "$1" say its version, take a screenshot and copy it.
try_cli() {
  echo "Trying $1"
  [[ $("$1" --version) == "$CLI_BIN $VERSION" ]]
  # Without -noreset, Xvfb starts over whenever nothing is connected.
  # shellcheck disable=SC2016
  timeout 120 env XDG_CONFIG_HOME="$home/config" XDG_RUNTIME_DIR="$home" \
    xvfb-run -a -s "-screen 0 1280x1024x24 -noreset" bash -ec '
      "$1" full --clipboard --output "$2/shot.png"
      xclip -selection clipboard -target image/png -out | file - | grep "PNG image"
      # Ends the process that keeps the picture.
      echo | xclip -selection clipboard
    ' bash "$1" "$home"
  file "$home/shot.png" | grep "PNG image"
}

desktop-file-validate "$ROOT/target/packaging/deb/usr/share/applications/$APP_ID.desktop"
dpkg-deb --info "$deb"
dpkg-deb --contents "$deb"
# No changelog or manual page; not made with the usual Debian tools; and the
# names of functions are left in, for the backtrace of a crash in the log.
lintian --fail-on error \
  --suppress-tags no-changelog,embedded-library,unstripped-binary-or-object "$deb"

sudo apt-get install -y --no-install-recommends "$deb"
try_out "$APP_BIN"
try_cli "$CLI_BIN"
[[ -s /usr/share/bash-completion/completions/$CLI_BIN ]]
sudo apt-get remove -y "$APP_BIN"
if command -v "$APP_BIN"; then
  echo "It is still there after removing the package." >&2
  exit 1
fi

export APPIMAGE_EXTRACT_AND_RUN=1
try_out "$appimage"
ln -s "$appimage" "$home/$CLI_BIN"
try_cli "$home/$CLI_BIN"
