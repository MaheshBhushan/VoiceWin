#!/usr/bin/env bash
#
# Builds VoiceWin and installs it for the current user (no root required):
# the binary in ~/.local/bin, the icon, and an application launcher entry.
#
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"
cargo build --release --locked
BINARY="${CARGO_TARGET_DIR:-target}/release/voicewin"

BIN_DIR="$HOME/.local/bin"
ICON_DIR="$HOME/.local/share/icons/hicolor/512x512/apps"
APP_DIR="$HOME/.local/share/applications"
DESKTOP_FILE="$APP_DIR/voicewin.desktop"

mkdir -p "$BIN_DIR" "$ICON_DIR" "$APP_DIR"
install -m 755 "$BINARY" "$BIN_DIR/voicewin"
install -m 644 assets/icon.png "$ICON_DIR/voicewin.png"

cat > "$DESKTOP_FILE" <<EOF
[Desktop Entry]
Type=Application
Name=VoiceWin
GenericName=Speech to Text
Comment=Speech-to-text transcription with auto-paste
Exec=$BIN_DIR/voicewin
Icon=voicewin
Terminal=false
Categories=Utility;
Keywords=voice;speech;transcription;dictation;stt;
StartupNotify=false
StartupWMClass=voicewin
EOF
chmod 644 "$DESKTOP_FILE"

# Refresh the menu caches so the entry shows up immediately.
update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
{ kbuildsycoca6 || kbuildsycoca5; } >/dev/null 2>&1 || true
gtk-update-icon-cache "$HOME/.local/share/icons/hicolor" >/dev/null 2>&1 || true

echo "Installed:"
echo "  binary   -> $BIN_DIR/voicewin"
echo "  icon     -> $ICON_DIR/voicewin.png"
echo "  launcher -> $DESKTOP_FILE"
echo "If VoiceWin is running, exit it from the tray icon and start it again."
