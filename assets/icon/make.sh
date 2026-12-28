#!/usr/bin/env bash
# Makes the PNG, ICO and ICNS icons, and the PNGs of the logo, from the SVGs. Run it after changing those.
# Needs rsvg-convert (librsvg2-bin) and Python with Pillow.
set -euo pipefail
cd "$(dirname "$0")"

for size in 16 32; do
  rsvg-convert -w "$size" -h "$size" icon-small.svg -o "icon-$size.png"
done
for size in 48 64 128 256 512; do
  rsvg-convert -w "$size" -h "$size" icon.svg -o "icon-$size.png"
done
rsvg-convert -w 600 ../logo.svg -o ../logo.png
# The logo for the top bar of the app: without its background, and white so the app can give it any colour.
sed -e 's/viewBox="[^"]*"/viewBox="108 127 1000 225.8"/' -e '/<rect width="1200"/d' -e 's/<g fill="[^"]*"/<g fill="#fff"/' \
  ../logo.svg | rsvg-convert -w 248 -h 56 -o ../logo-small.png

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
rsvg-convert -w 1024 -h 1024 icon.svg -o "$tmp/1024.png"

python3 - "$tmp/1024.png" <<'PY'
import sys
from PIL import Image

sizes = [16, 32, 48, 64, 128, 256]
images = [Image.open(f"icon-{size}.png").convert("RGBA") for size in sizes]
images[-1].save(
    "icon.ico", sizes=[(size, size) for size in sizes], append_images=images[:-1]
)

# macOS icons have a wider margin around them, so they match the others in the Dock.
full = Image.open(sys.argv[1]).convert("RGBA")
inner = full.crop((48, 48, 976, 976)).resize((824, 824), Image.LANCZOS)
mac = Image.new("RGBA", (1024, 1024))
mac.paste(inner, (100, 100))
mac.save("icon.icns")
PY
