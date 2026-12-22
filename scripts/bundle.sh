#!/bin/zsh
# Builds dist/DeskCaptain.app. Signing with a stable identity lets macOS remember the
# permissions you granted across rebuilds; an ad-hoc signature would lose them every time.
set -euo pipefail
cd "${0:A:h}/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release
app=dist/DeskCaptain.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/deskcaptain "$app/Contents/MacOS/deskcaptain"
set_dir=$(mktemp -d)/icon.iconset
mkdir -p "$set_dir"
for s in 16 32 128 256 512; do
  sips -z $s $s icons/icon.png --out "$set_dir/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) icons/icon.png --out "$set_dir/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o "$app/Contents/Resources/icon.icns"
cat > "$app/Contents/Info.plist" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>local.deskcaptain.app</string>
  <key>CFBundleName</key><string>DeskCaptain</string>
  <key>CFBundleExecutable</key><string>deskcaptain</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>To let you speak to DeskCaptain instead of typing. Recordings stay on this Mac.</string>
</dict></plist>
P
identity=$(security find-identity -v -p codesigning | awk '/[0-9]+\)/ {print $2; exit}')
codesign --force --options runtime --entitlements scripts/entitlements.plist --sign "${identity:--}" "$app"
echo "Built $app"
