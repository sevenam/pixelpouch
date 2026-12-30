#!/usr/bin/env bash
# Builds the app for Intel and Apple silicon and packs it into a .dmg, in
# target/dist.
#
# With MACOS_SIGN_IDENTITY (the name of a "Developer ID Application" certificate
# in the keychain) it is signed. With NOTARY_KEY (the path of an App Store
# Connect API key), NOTARY_KEY_ID and NOTARY_ISSUER_ID it is notarised as well.
# Without them it gets an ad-hoc signature, which Apple silicon needs to run it
# at all, but Gatekeeper warns about.
set -euo pipefail
# shellcheck source=../common.sh
source "$(dirname "$0")/../common.sh"

export MACOSX_DEPLOYMENT_TARGET=12.0
targets=(aarch64-apple-darwin x86_64-apple-darwin)
rustup target add "${targets[@]}"
for target in "${targets[@]}"; do
  cargo build --release --locked -p "$APP_CRATE" -p "$CLI_BIN" --target "$target"
done

work=$ROOT/target/packaging
rm -rf "$work"
app=$work/dmg/$APP_NAME.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for bin in "$APP_BIN" "$CLI_BIN"; do
  binaries=()
  for target in "${targets[@]}"; do
    binaries+=("$ROOT/target/$target/release/$bin")
  done
  lipo -create -output "$app/Contents/MacOS/$bin" "${binaries[@]}"
done
# macOS 12.0 to 12.2 don't have this framework.
for bin in "$APP_BIN" "$CLI_BIN"; do
  if otool -l "$app/Contents/MacOS/$bin" | grep -B3 ScreenCaptureKit | grep -qw LC_LOAD_DYLIB; then
    echo "error: $bin doesn't start without ScreenCaptureKit" >&2
    exit 1
  fi
done
fill_in "$ROOT/packaging/macos/Info.plist.in" >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
cp "$ROOT/assets/icon/icon.icns" "$app/Contents/Resources/icon.icns"
cp "$ROOT/LICENSE" "$ROOT/THIRD-PARTY-LICENSES.txt" "$app/Contents/Resources/"

# Signs $1; further arguments are for codesign.
sign() {
  local what=$1
  shift
  if [[ -n ${MACOS_SIGN_IDENTITY:-} ]]; then
    codesign --force --options runtime --timestamp --sign "$MACOS_SIGN_IDENTITY" "$@" "$what"
  else
    codesign --force --sign - "$@" "$what"
  fi
}

# Has Apple check $1 and waits for the verdict.
notarise() {
  local result id
  result=$(xcrun notarytool submit "$1" --wait --timeout 30m --output-format json \
    --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID")
  echo "$result"
  if [[ $(plutil -extract status raw - <<<"$result") != Accepted ]]; then
    id=$(plutil -extract id raw - <<<"$result")
    xcrun notarytool log "$id" \
      --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID"
    return 1
  fi
}

# What is inside comes first.
sign "$app/Contents/MacOS/$CLI_BIN" --entitlements "$ROOT/packaging/macos/app.entitlements"
sign "$app" --entitlements "$ROOT/packaging/macos/app.entitlements"
codesign --verify --strict --verbose=2 "$app"

if [[ -n ${NOTARY_KEY:-} ]]; then
  # The app has its own ticket too, so it also opens offline once it has been
  # copied out of the image.
  ditto -c -k --keepParent "$app" "$work/app.zip"
  notarise "$work/app.zip"
  xcrun stapler staple "$app"
fi

ln -s /Applications "$work/dmg/Applications"
dmg=$DIST/$APP_NAME-$VERSION-macos-universal.dmg
rm -f "$dmg"
hdiutil create -volname "$APP_NAME" -srcfolder "$work/dmg" -fs HFS+ -format UDZO "$dmg"
if [[ -n ${MACOS_SIGN_IDENTITY:-} ]]; then
  sign "$dmg"
fi
if [[ -n ${NOTARY_KEY:-} ]]; then
  notarise "$dmg"
  xcrun stapler staple "$dmg"
fi
