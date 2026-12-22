#!/usr/bin/env bash
# Packs target/release into an .msi, in target/dist. Runs in Git Bash.
#
# Needs WiX 5, which `dotnet tool install --global wix --version 5.0.2` installs.
# (WiX 6 and later ask for a yearly fee from those who earn money with it.)
set -euo pipefail
# shellcheck source=../common.sh
source "$(dirname "$0")/../common.sh"

root=$(cygpath -m "$ROOT")
defines=()
for name in APP_NAME APP_BIN APP_SUMMARY PUBLISHER REPOSITORY NUMERIC_VERSION MSI_UPGRADE_CODE; do
  defines+=(-d "$name=${!name}")
done
wix build "$root/packaging/windows/installer.wxs" -arch x64 "${defines[@]}" \
  -d "ROOT=$root" -d "EXE=$root/target/release/$APP_BIN.exe" -pdbtype none \
  -o "$(cygpath -m "$DIST")/$APP_NAME-$VERSION-windows-x64.msi"
