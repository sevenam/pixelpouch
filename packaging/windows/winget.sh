#!/usr/bin/env bash
# Writes the winget manifest for the .msi in target/dist to
# target/dist-winget. $1 is the product code of the .msi, if known.
set -euo pipefail
# shellcheck source=../common.sh
source "$(dirname "$0")/../common.sh"

msi=$APP_NAME-$VERSION-windows-x64.msi
hash=$(sha256sum "$DIST/$msi" | cut -d' ' -f1 | tr a-f A-F)
out=$ROOT/target/dist-winget
rm -rf "$out"
mkdir -p "$out"

# $1 is the manifest type.
header() {
  echo "# yaml-language-server: \$schema=https://aka.ms/winget-manifest.$1.1.12.0.schema.json"
  echo
  echo "PackageIdentifier: $WINGET_ID"
  echo "PackageVersion: $VERSION"
}
footer() {
  echo "ManifestType: $1"
  echo "ManifestVersion: 1.12.0"
}

{
  header version
  echo "DefaultLocale: en-US"
  footer version
} >"$out/$WINGET_ID.yaml"

{
  header installer
  cat <<EOF
InstallerType: wix
Scope: user
UpgradeBehavior: install
MinimumOSVersion: 10.0.17763.0
EOF
  if [[ -n ${1:-} ]]; then
    echo "ProductCode: '$1'"
  fi
  cat <<EOF
Installers:
- Architecture: x64
  InstallerUrl: $REPOSITORY/releases/download/v$VERSION/$msi
  InstallerSha256: $hash
EOF
  footer installer
} >"$out/$WINGET_ID.installer.yaml"

{
  header defaultLocale
  cat <<EOF
PackageLocale: en-US
Publisher: $PUBLISHER
PublisherUrl: ${REPOSITORY%/*}
PackageName: $APP_NAME
PackageUrl: $REPOSITORY
License: $LICENSE
LicenseUrl: $REPOSITORY/blob/v$VERSION/LICENSE
ShortDescription: $APP_SUMMARY
Moniker: $APP_BIN
Tags:
- annotation
- capture
- screen-capture
- screenshot
ReleaseNotesUrl: $REPOSITORY/releases/tag/v$VERSION
EOF
  footer defaultLocale
} >"$out/$WINGET_ID.locale.en-US.yaml"
