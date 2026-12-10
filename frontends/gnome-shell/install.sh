#!/bin/bash
# Install the Cooling Control GNOME Shell extension for the current user.
# Run as your normal user, not with sudo.
set -euo pipefail

UUID=cooling-control@local
SRC="$(cd "$(dirname "$0")" && pwd)/$UUID"
DEST="${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/$UUID"

if [ "$EUID" -eq 0 ]; then
    echo "Run this as your normal user, not root: the extension installs into your home directory." >&2
    exit 1
fi

mkdir -p "$DEST"
cp "$SRC"/metadata.json "$SRC"/*.js "$SRC"/stylesheet.css "$DEST"/
echo "Installed to $DEST"

# The running shell only learns about a new extension at the next login on
# Wayland, so mark it enabled in settings directly; it loads on next login.
if gnome-extensions enable "$UUID" 2>/dev/null; then
    echo "Enabled. If the extension was already loaded, log out and back in to pick up changes."
else
    python3 - "$UUID" <<'PY'
import ast, subprocess, sys
uuid = sys.argv[1]
raw = subprocess.run(["gsettings", "get", "org.gnome.shell", "enabled-extensions"],
                     capture_output=True, text=True, check=True).stdout.strip()
current = ast.literal_eval(raw.removeprefix("@as "))
if uuid not in current:
    current.append(uuid)
    subprocess.run(["gsettings", "set", "org.gnome.shell", "enabled-extensions", str(current)], check=True)
PY
    echo "Enabled for next login. Log out and back in to load it."
fi

# The Extensions app's main switch overrides every per-extension setting.
if [ "$(gsettings get org.gnome.shell disable-user-extensions)" = "true" ]; then
    echo
    echo "WARNING: user extensions are switched off globally, so this one will not load."
    echo "Turn them on in the Extensions app, or run:"
    echo "  gsettings set org.gnome.shell disable-user-extensions false"
fi
