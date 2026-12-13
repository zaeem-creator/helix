#!/usr/bin/env bash
# Helix Core installer for Apple Silicon Mac mini (M6, 16 GB RAM).
# Idempotent: safe to re-run after git pull.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
LABEL="com.helix.core"
TEMPLATE="$REPO/scripts/macos/$LABEL.plist"
AGENT_DIR="$HOME/Library/LaunchAgents"
AGENT="$AGENT_DIR/$LABEL.plist"

say() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "Run this installer on your Mac mini (macOS)." >&2
    exit 1
fi

say "Building release binary (helix)"
cd "$REPO"
cargo build --release -p helix-cli

mkdir -p "$REPO/data" "$AGENT_DIR"
if [[ ! -f "$REPO/config.toml" ]]; then
    cp "$REPO/config.toml.example" "$REPO/config.toml"
    say "Created config.toml from example (set [node] role = \"core\" and name = \"mac\")"
fi
if [[ ! -f "$REPO/.env" ]]; then
    cp "$REPO/.env.example" "$REPO/.env"
    say "Created .env from example (set HELIX_REMOTE_TOKEN)"
fi

say "Installing LaunchAgent $LABEL"
sed -e "s|__REPO__|$REPO|g" -e "s|__HOME__|$HOME|g" "$TEMPLATE" > "$AGENT"
launchctl bootout "gui/$(id -u)/$LABEL" 2>/dev/null || true
launchctl bootstrap "gui/$(id -u)" "$AGENT"
launchctl kickstart -k "gui/$(id -u)/$LABEL"

VOICE_LABEL="com.helix.voice-models"
if [[ -x "$REPO/.venv-voice/bin/python" ]]; then
    say "Installing LaunchAgent $VOICE_LABEL (Kokoro-82M + Silero VAD + Whisper)"
    sed -e "s|__REPO__|$REPO|g" -e "s|__HOME__|$HOME|g" "$REPO/scripts/macos/$VOICE_LABEL.plist" > "$AGENT_DIR/$VOICE_LABEL.plist"
    launchctl bootout "gui/$(id -u)/$VOICE_LABEL" 2>/dev/null || true
    launchctl bootstrap "gui/$(id -u)" "$AGENT_DIR/$VOICE_LABEL.plist"
    launchctl kickstart -k "gui/$(id -u)/$VOICE_LABEL"
fi

if command -v tailscale >/dev/null 2>&1; then
    say "Enabling Tailscale Serve HTTPS -> 127.0.0.1:7700"
    tailscale serve --bg 7700 || true
fi

say "Done! Grant Microphone, Accessibility, Screen Recording, Automation, and Full Disk Access (for iMessage) to:"
echo "    $REPO/target/release/helix"
