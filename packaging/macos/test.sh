#!/usr/bin/env bash
# Tries the disk image in target/dist: checks what is in it, and starts and
# quits the app. Meant for CI.
set -euo pipefail
# shellcheck source=../common.sh
source "$(dirname "$0")/../common.sh"

mount=$(mktemp -d)
copy=$(mktemp -d)
hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$DIST"/*.dmg
trap 'hdiutil detach "$mount" -force || true' EXIT
[[ $(readlink "$mount/Applications") == /Applications ]]
ditto "$mount/$APP_NAME.app" "$copy/$APP_NAME.app"

app=$copy/$APP_NAME.app
exe=$app/Contents/MacOS/$APP_BIN
codesign --verify --deep --strict --verbose=2 "$app"
[[ -s $app/Contents/Resources/THIRD-PARTY-LICENSES.txt ]]
cli=$app/Contents/MacOS/$CLI_BIN
for bin in "$exe" "$cli"; do
  lipo "$bin" -verify_arch arm64 x86_64
done
[[ $("$exe" --version) == "$APP_NAME $VERSION" ]]
# As the README has it.
ln -s "$cli" "$copy/$CLI_BIN"
[[ $("$copy/$CLI_BIN" --version) == "$CLI_BIN $VERSION" ]]
"$copy/$CLI_BIN" full --output "$copy/shot.png"
[[ -s $copy/shot.png ]]
if [[ -n ${NOTARY_KEY:-} ]]; then
  xcrun stapler validate "$app"
  spctl --assess --type execute --verbose=2 "$app"
fi

"$exe" & pid=$!
sleep 15
kill -0 "$pid"
grep " starting " "$HOME/Library/Application Support/$APP_NAME/logs/$APP_BIN.log"
"$exe" --quit
wait "$pid"
