#!/bin/sh
set -eu

# A fresh rustup install only adds cargo to PATH in new login shells.
if ! command -v cargo >/dev/null 2>&1 && [ -r "$HOME/.cargo/env" ]; then
    . "$HOME/.cargo/env"
fi

repo_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
cd "$repo_dir"

platform=$(uname -s)
case "$platform" in
    Linux|Darwin) ;;
    *) printf 'Akerflux installation is supported on Linux and macOS.\n' >&2; exit 1 ;;
esac

bin_dir="$HOME/.local/bin"
icon="$repo_dir/ui/icons/akerflux.png"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$repo_dir/target"}"
mkdir -p "$repo_dir/.tmp"
set --
if [ "$platform" = Linux ] && [ -z "${SLINT_NO_QT+x}" ] &&
    command -v qmake6 >/dev/null 2>&1 && command -v pkg-config >/dev/null 2>&1 &&
    pkg-config --exists Qt6Widgets Qt6WaylandClient; then
    set -- --features wayland-file-drop
fi
TMPDIR="$repo_dir/.tmp" cargo build --locked --release --bin akerflux "$@"
binary="$CARGO_TARGET_DIR/release/akerflux"

install_linux() {
    case "${XDG_DATA_HOME:-}" in
        /*) data_dir="$XDG_DATA_HOME" ;;
        *) data_dir="$HOME/.local/share" ;;
    esac
    icon_dir="$data_dir/icons/hicolor/scalable/apps"
    applications="$data_dir/applications"
    mkdir -p "$bin_dir" "$icon_dir" "$applications"
    install -m 755 "$binary" "$bin_dir/akerflux"
    install -m 644 "$repo_dir/ui/icons/akerflux.svg" "$icon_dir/akerflux.svg"
    desktop="$applications/akerflux.desktop"
    # Exec quoting is applied before desktop entry string escaping.
    exec_path=$(printf '%s' "$bin_dir/akerflux" | sed 's/["`$\\]/\\&/g; s/\\/\\\\/g; s/%/%%/g')
    cat > "$desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Akerflux
Comment=Manage coding agent conversations
Exec="$exec_path"
Icon=akerflux
Terminal=false
Categories=Development;
StartupWMClass=akerflux
EOF
    chmod 644 "$desktop"
}

install_macos() {
    app="$HOME/Applications/Akerflux.app"
    contents="$app/Contents"
    scratch=$(mktemp -d "$repo_dir/.tmp/install.XXXXXXXX")
    trap 'rm -rf -- "$scratch"' EXIT
    iconset="$scratch/Akerflux.iconset"
    mkdir "$iconset"
    for size in 16 32 128 256 512; do
        sips -z "$size" "$size" "$icon" --out "$iconset/icon_${size}x${size}.png" >/dev/null
        double=$((size * 2))
        sips -z "$double" "$double" "$icon" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns -o "$scratch/Akerflux.icns" "$iconset"
    version=$("$binary" --version)
    cat > "$scratch/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Akerflux</string>
    <key>CFBundleIdentifier</key><string>app.akerflux.desktop</string>
    <key>CFBundleExecutable</key><string>akerflux</string>
    <key>CFBundleIconFile</key><string>Akerflux.icns</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${version#akerflux }</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF
    plutil -lint "$scratch/Info.plist"
    mkdir -p "$contents/MacOS" "$contents/Resources" "$bin_dir"
    install -m 755 "$binary" "$contents/MacOS/akerflux"
    install -m 644 "$scratch/Akerflux.icns" "$contents/Resources/Akerflux.icns"
    install -m 644 "$scratch/Info.plist" "$contents/Info.plist"
    codesign --force --sign - "$app"
    ln -sfn "$contents/MacOS/akerflux" "$bin_dir/akerflux"
}

case "$platform" in
    Linux) install_linux ;;
    Darwin) install_macos ;;
esac
printf 'Installed Akerflux. CLI: %s\n' "$bin_dir/akerflux"
