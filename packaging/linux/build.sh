#!/usr/bin/env bash
# Packs target/release into a .deb and an AppImage, in target/dist.
#
# They run on systems with the glibc of the one they are built on, or a newer
# one. Needs dpkg-dev, curl, and the libraries the app is built with.
set -euo pipefail
# shellcheck source=../common.sh
source "$(dirname "$0")/../common.sh"

work=$ROOT/target/packaging
rm -rf "$work"
mkdir -p "$work"

# Installs the app's files under $1, as they would be in /.
install_files() {
  install -Dm755 -t "$1/usr/bin" "$ROOT/target/release/$APP_BIN" "$ROOT/target/release/$CLI_BIN"
  install -d "$1/usr/share/applications"
  fill_in "$ROOT/packaging/linux/app.desktop.in" >"$1/usr/share/applications/$APP_ID.desktop"
  chmod 644 "$1/usr/share/applications/$APP_ID.desktop"
  local size
  for size in 16 32 48 64 128 256 512; do
    install -Dm644 "$ROOT/assets/icon/icon-$size.png" \
      "$1/usr/share/icons/hicolor/${size}x$size/apps/$APP_ID.png"
  done
  install -Dm644 "$ROOT/assets/icon/icon.svg" \
    "$1/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg"
}

# Has bash, zsh and fish complete the arguments of the terminal program.
install_completions() {
  local cli=$1/usr/bin/$CLI_BIN share=$1/usr/share
  install -d "$share/bash-completion/completions" "$share/zsh/vendor-completions" \
    "$share/fish/vendor_completions.d"
  "$cli" completions bash >"$share/bash-completion/completions/$CLI_BIN"
  "$cli" completions zsh >"$share/zsh/vendor-completions/_$CLI_BIN"
  "$cli" completions fish >"$share/fish/vendor_completions.d/$CLI_BIN.fish"
}

build_deb() {
  local root=$work/deb arch depends
  arch=$(dpkg --print-architecture)
  install_files "$root"
  install_completions "$root"
  install -d "$root/usr/share/doc/$APP_BIN"
  {
    cat "$ROOT/LICENSE"
    printf '\n\n'
    cat "$ROOT/THIRD-PARTY-LICENSES.txt"
  } >"$root/usr/share/doc/$APP_BIN/copyright"
  chmod 644 "$root/usr/share/doc/$APP_BIN/copyright"

  # What the programs are linked with. dpkg-shlibdeps insists on a source package.
  mkdir -p "$work/shlibs/debian"
  printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$APP_BIN" "$APP_BIN" \
    >"$work/shlibs/debian/control"
  depends=$(cd "$work/shlibs" && dpkg-shlibdeps -O "$root/usr/bin/$APP_BIN" "$root/usr/bin/$CLI_BIN" |
    sed -n 's/^shlibs:Depends=//p')
  # What it loads when it starts, so the above doesn't see it: windows (winit)
  # and graphics (wgpu).
  depends+=", libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2"
  depends+=", libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libegl1"

  mkdir "$root/DEBIAN"
  cat >"$root/DEBIAN/control" <<EOF
Package: $APP_BIN
Version: ${VERSION/-/\~}
Architecture: $arch
Maintainer: $MAINTAINER
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $depends
Recommends: libvulkan1, mesa-vulkan-drivers, tesseract-ocr, ffmpeg, xdg-desktop-portal, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-ugly, gstreamer1.0-libav
Section: graphics
Priority: optional
Homepage: $REPOSITORY
Description: $APP_SUMMARY
 Captures a region, a window or the whole screen, keeps the screenshots in a
 library that can be searched by the text in them, and draws arrows, boxes and
 text on them. $CLI_BIN does the capturing from a terminal or a script.
EOF
  dpkg-deb --root-owner-group --build "$root" "$DIST/${APP_BIN}_${VERSION/-/\~}_$arch.deb"
}

# Downloads $1 to $2 and checks that its SHA-256 is $3.
download() {
  curl -fsSL --retry 3 -o "$2" "$1"
  echo "$3  $2" | sha256sum --check --quiet
  chmod +x "$2"
}

build_appimage() {
  local appdir=$work/AppDir arch lib libs=()
  arch=$(uname -m)
  if [[ $arch != x86_64 ]]; then
    echo "The AppImage tools are only pinned for x86_64." >&2
    return 1
  fi
  download "https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage" \
    "$work/linuxdeploy" c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
  download "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64" \
    "$work/runtime" 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

  install_files "$appdir"
  install -Dm644 -t "$appdir/usr/share/doc/$APP_BIN" "$ROOT/LICENSE" "$ROOT/THIRD-PARTY-LICENSES.txt"
  # Loaded when it starts, and not on every system.
  for lib in libXcursor.so.1 libXi.so.6 libXrandr.so.2 libxkbcommon.so.0 libxkbcommon-x11.so.0; do
    libs+=(--library "$(ldconfig -p | awk -v lib="$lib" '$1 == lib && /x86-64/ { print $NF; exit }')")
  done
  fill_in "$ROOT/packaging/linux/AppRun.in" >"$work/AppRun"
  chmod 755 "$work/AppRun"
  # The tools are AppImages too; this way they don't need FUSE. Cargo
  # stripped the binary already, except for what the log of a crash needs.
  APPIMAGE_EXTRACT_AND_RUN=1 NO_STRIP=1 ARCH=$arch \
    LDAI_RUNTIME_FILE=$work/runtime \
    LDAI_OUTPUT=$DIST/$APP_NAME-$VERSION-linux-$arch.AppImage \
    "$work/linuxdeploy" --appdir "$appdir" "${libs[@]}" \
    --desktop-file "$appdir/usr/share/applications/$APP_ID.desktop" \
    --custom-apprun "$work/AppRun" \
    --output appimage
}

build_deb
build_appimage
