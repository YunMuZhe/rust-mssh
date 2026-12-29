#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export PATH="$HOME/.cargo/bin:/opt/homebrew/opt/llvm/bin:/opt/homebrew/bin:$PATH"

TARGET_MODE="${1:-all}"
mkdir -p dist

build_macos() {
    echo "==> [macOS] Building release binary..."
    cargo build --release

    local APP="dist/rust-mssh.app"
    rm -rf "$APP"
    mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
    cp target/release/rust-mssh "$APP/Contents/MacOS/rust-mssh"
    cp assets/icon.icns "$APP/Contents/Resources/icon.icns"
    cp assets/icon.png "$APP/Contents/Resources/icon.png"

    cat << 'EOF' > "$APP/Contents/Info.plist"
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>rust-mssh</string>
  <key>CFBundleDisplayName</key>
  <string>rust-mssh</string>
  <key>CFBundleIdentifier</key>
  <string>com.yunmuzhe.rust-mssh</string>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleExecutable</key>
  <string>rust-mssh</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF

    codesign --force --deep --sign - "$APP"
    echo "==> [macOS] Done: $ROOT_DIR/$APP"
    ls -lh "$APP/Contents/MacOS/rust-mssh"
}

build_windows() {
    echo "==> [Windows] Cross-compiling x86_64-pc-windows-msvc release exe via cargo-xwin..."
    cargo xwin build --release --target x86_64-pc-windows-msvc
    cp target/x86_64-pc-windows-msvc/release/rust-mssh.exe dist/rust-mssh-windows-x86_64.exe
    echo "==> [Windows] Done: $ROOT_DIR/dist/rust-mssh-windows-x86_64.exe"
    ls -lh dist/rust-mssh-windows-x86_64.exe
}

case "$TARGET_MODE" in
    mac|macos)
        build_macos
        ;;
    win|windows)
        build_windows
        ;;
    all)
        build_macos
        build_windows
        ;;
    *)
        echo "Usage: $0 [all|mac|win]"
        exit 1
        ;;
esac
