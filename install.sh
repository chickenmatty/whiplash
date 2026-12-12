#!/bin/sh
# Build Whiplash and install it as a macOS app.
# Usage: ./install.sh [destination folder, default /Applications]
set -eu
cd "$(dirname "$0")"

dest="${1:-/Applications}"
app="$dest/Whiplash.app"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/app/Cargo.toml)

cargo build --release -p whiplash

staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
contents="$staging/Whiplash.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
cp assets/Whiplash.icns "$contents/Resources/"
cp "${CARGO_TARGET_DIR:-target}/release/whiplash" "$contents/MacOS/whiplash"

cat >"$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Whiplash</string>
    <key>CFBundleDisplayName</key><string>Whiplash</string>
    <key>CFBundleIdentifier</key><string>dev.whiplash.editor</string>
    <key>CFBundleExecutable</key><string>whiplash</string>
    <key>CFBundleIconFile</key><string>Whiplash</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.video</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

codesign --force --sign - "$staging/Whiplash.app"

mkdir -p "$dest"
rm -rf "$app"
mv "$staging/Whiplash.app" "$app"
echo "Installed $app"
