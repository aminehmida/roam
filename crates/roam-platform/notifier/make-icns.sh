#!/bin/sh
# Make roam.icns from icon.svg (1024×1024 viewBox). Needs rsvg-convert
# (brew install librsvg) and iconutil (macOS). Run after changing icon.svg;
# roam.icns is committed so builds need neither tool.
set -eu
cd "$(dirname "$0")"
set_dir=$(mktemp -d)/roam.iconset
mkdir -p "$set_dir"
for size in 16 32 128 256 512; do
  rsvg-convert -w "$size" -h "$size" icon.svg -o "$set_dir/icon_${size}x${size}.png"
  double=$((size * 2))
  rsvg-convert -w "$double" -h "$double" icon.svg -o "$set_dir/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$set_dir" -o roam.icns
rm -rf "$(dirname "$set_dir")"
echo "wrote $(pwd)/roam.icns"
