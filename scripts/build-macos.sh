#!/usr/bin/env bash
# Builds the macOS client into dist/macos/typeless-free.app, and the server
# (handy for trying everything on one Mac) into dist/macos/typeless-server.
set -euo pipefail
cd "$(dirname "$0")/.."
export MACOSX_DEPLOYMENT_TARGET=12.0
# ggml's Metal code checks the macOS version at run time. The function for that
# is in clang's runtime library, which rustc does not link.
export RUSTFLAGS="-C link-arg=$(xcrun clang --print-runtime-dir)/libclang_rt.osx.a"

cargo build --release -p engine-stt -p engine-llm --features engine-llm/metal
ENGINE_DIR=$PWD/target/release cargo build --release -p server -p client

app=dist/macos/typeless-free.app
rm -rf "$app" && mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/typeless-free "$app/Contents/MacOS/"
cp target/release/typeless-server dist/macos/

icons=$(mktemp -d)/icon.iconset && mkdir "$icons"
for size in 16 32 128 256 512; do
  sips -s format png -z $size $size assets/icon.svg --out "$icons/icon_${size}x${size}.png" >/dev/null
  sips -s format png -z $((size * 2)) $((size * 2)) assets/icon.svg --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/icon.icns"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>typeless-free</string>
  <key>CFBundleIdentifier</key><string>free.typeless.client</string>
  <key>CFBundleExecutable</key><string>typeless-free</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Your voice is recorded while you dictate. It stays on this computer unless you choose to use your own AI server.</string>
  <key>NSLocalNetworkUsageDescription</key><string>Connects to the AI server on your network.</string>
</dict></plist>
EOF
# Ad-hoc signature: enough to run locally. macOS asks for the permissions
# again after every rebuild because the signature changes.
codesign --force --sign - "$app"
ls -la dist/macos
