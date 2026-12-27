#!/usr/bin/env bash
# Builds target/Cransweep.app from a release build and assets/icon.png.
# With --install it also copies the app to ~/Applications.
#
# CRANSWEEP_VERSION sets the version of the app. It defaults to the version in Cargo.toml.
# CRANSWEEP_SIGN_IDENTITY names a Developer ID identity. The app then gets the hardened runtime and
# a time stamp. Without it the app gets an ad-hoc signature, which runs only on the Mac that built it
# or after the quarantine flag is removed.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release --locked

app="target/Cransweep.app"
work="$(mktemp -d)"
iconset="$work/Cransweep.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" assets/icon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" assets/icon.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done

staging="$work/Cransweep.app"
mkdir -p "$staging/Contents/MacOS" "$staging/Contents/Resources"
cp target/release/cransweep "$staging/Contents/MacOS/Cransweep"
iconutil -c icns "$iconset" -o "$staging/Contents/Resources/Cransweep.icns"
version="${CRANSWEEP_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
cat > "$staging/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Cransweep</string>
  <key>CFBundleDisplayName</key><string>Cransweep</string>
  <key>CFBundleIdentifier</key><string>dev.cranpose.cransweep</string>
  <key>CFBundleExecutable</key><string>Cransweep</string>
  <key>CFBundleIconFile</key><string>Cransweep</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSDesktopFolderUsageDescription</key><string>Cransweep looks here for big files that nobody touched for long. It deletes only the files that you tick.</string>
  <key>NSDocumentsFolderUsageDescription</key><string>Cransweep looks here for big files that nobody touched for long. It deletes only the files that you tick.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>Cransweep looks here for big files that nobody touched for long. It deletes only the files that you tick.</string>
  <key>NSRemovableVolumesUsageDescription</key><string>Cransweep looks on attached disks for big files that nobody touched for long. It deletes only the files that you tick.</string>
</dict>
</plist>
PLIST
identity="${CRANSWEEP_SIGN_IDENTITY:--}"
if [[ "$identity" == "-" ]]; then
  codesign --force --sign - "$staging"
else
  codesign --force --options runtime --timestamp --sign "$identity" "$staging"
fi
codesign --verify --strict "$staging"

rm -rf "$app"
mv "$staging" "$app"
echo "built $app $version"

if [[ "${1:-}" == "--install" ]]; then
  mkdir -p "$HOME/Applications"
  rm -rf "$HOME/Applications/Cransweep.app"
  ditto "$app" "$HOME/Applications/Cransweep.app"
  echo "installed $HOME/Applications/Cransweep.app"
fi
