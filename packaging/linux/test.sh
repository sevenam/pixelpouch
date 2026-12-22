#!/usr/bin/env bash
# Tries the packages in target/dist: checks them, installs the .deb (with sudo),
# and starts and quits the app from both. Meant for CI, as it leaves things
# behind. Needs desktop-file-utils, lintian, xvfb and dbus-x11.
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
  timeout 120 env HOME="$home" XDG_CONFIG_HOME="$home/config" XDG_RUNTIME_DIR="$home" \
    APPIMAGE_EXTRACT_AND_RUN=1 xvfb-run -a dbus-run-session -- bash -c '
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
}

desktop-file-validate "$ROOT/target/packaging/deb/usr/share/applications/$APP_ID.desktop"
dpkg-deb --info "$deb"
dpkg-deb --contents "$deb"
# No changelog or manual page; and not made with the usual Debian tools.
lintian --fail-on error --suppress-tags no-changelog,embedded-library "$deb"

sudo apt-get install -y --no-install-recommends "$deb"
try_out "$APP_BIN"
sudo apt-get remove -y "$APP_BIN"
if command -v "$APP_BIN"; then
  echo "It is still there after removing the package." >&2
  exit 1
fi

APPIMAGE_EXTRACT_AND_RUN=1 try_out "$appimage"
