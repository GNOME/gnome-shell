#!/bin/sh
# Builds lnome and installs it for the current user into ~/.local/lnome (no root needed),
# plus the systemd user units that lnome-session starts.
#
#   scripts/install-local.sh                 build + install
#   scripts/install-local.sh --reset-config  also move ~/.config/lnome/config.kdl aside, so the
#                                            current default config is written on next start
#
# The GDM login-menu entry needs root; the command for it is printed at the end.
set -eu

REPO=$(cd "$(dirname "$0")/.." && pwd)
PREFIX="$HOME/.local/lnome"
BIN="$PREFIX/bin"
UNITS="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
TARGET="${CARGO_TARGET_DIR:-$REPO/target}"
export PATH="$HOME/.cargo/bin:$PATH"

echo "==> building (dev profile, optimized; see Cargo.toml)"
cargo build --manifest-path "$REPO/Cargo.toml" -p niri -p lnome-shell

echo "==> installing to $BIN"
mkdir -p "$BIN" "$UNITS"
# Install via a temporary name + rename, so a running session's binaries aren't overwritten in place.
for f in niri lnome-shell; do
    install -m755 "$TARGET/debug/$f" "$BIN/.$f.new" && mv -f "$BIN/.$f.new" "$BIN/$f"
done
for f in lnome-session lnome-wallpaper lnome-lock lnome-shell-run; do
    install -m755 "$REPO/resources/$f" "$BIN/$f"
done

echo "==> lnome Settings (C/GTK4)"
cmake -S "$REPO/lnome-settings" -B "$TARGET/lnome-settings" -G Ninja >/dev/null
ninja -C "$TARGET/lnome-settings"
install -m755 "$TARGET/lnome-settings/lnome-settings" "$BIN/.lnome-settings.new" && mv -f "$BIN/.lnome-settings.new" "$BIN/lnome-settings"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$APPS"
install -m644 "$REPO/resources/lnome-settings.desktop" "$APPS/"
# Writes settings.ini (defaults on first run) and the settings.kdl that config.kdl includes.
"$BIN/lnome-settings" --apply

echo "==> lnome-askpass (C/GTK4): password prompt for ssh / git (SSH_ASKPASS in config.kdl)"
cmake -S "$REPO/lnome-askpass" -B "$TARGET/lnome-askpass" -G Ninja >/dev/null
ninja -C "$TARGET/lnome-askpass"
install -m755 "$TARGET/lnome-askpass/lnome-askpass" "$BIN/.lnome-askpass.new" && mv -f "$BIN/.lnome-askpass.new" "$BIN/lnome-askpass"

echo "==> lnome-dialogs (C/GTK4): polkit agent, logout inhibitors, Log Out / Power Off dialog"
cmake -S "$REPO/lnome-dialogs" -B "$TARGET/lnome-dialogs" -G Ninja >/dev/null
ninja -C "$TARGET/lnome-dialogs"
install -m755 "$TARGET/lnome-dialogs/lnome-dialogs" "$BIN/.lnome-dialogs.new" && mv -f "$BIN/.lnome-dialogs.new" "$BIN/lnome-dialogs"

# Do Not Disturb (quick settings) = mako's "do-not-disturb" mode. Only written if you have no mako config.
MAKO="${XDG_CONFIG_HOME:-$HOME/.config}/mako/config"
if [ ! -e "$MAKO" ]; then
    mkdir -p "$(dirname "$MAKO")"
    printf '# Written by lnome install-local.sh\n[mode=do-not-disturb]\ninvisible=1\n' >"$MAKO"
    makoctl reload 2>/dev/null || true
fi

echo "==> systemd user units in $UNITS"
install -m644 "$REPO/resources/lnome.service" "$REPO/resources/lnome-shutdown.target" "$UNITS/"
systemctl --user daemon-reload

# Portal backends for xdg-desktop-portal >= 1.17 (Debian 12's 1.16 ignores this file).
mkdir -p "${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal"
install -m644 "$REPO/resources/lnome-portals.conf" "${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal/"

# NVIDIA: without this, the driver keeps up to ~1 GB of freed VRAM per Wayland compositor
# (see niri's wiki, "Nvidia"). Per-user profile file; only written if you have none yet.
if [ -e /proc/driver/nvidia/version ]; then
    NVPROF="$HOME/.nv/nvidia-application-profiles-rc"
    if [ ! -e "$NVPROF" ]; then
        mkdir -p "$HOME/.nv"
        cat >"$NVPROF" <<'EOF'
{
    "rules": [
        {
            "pattern": { "feature": "procname", "matches": "niri" },
            "profile": "Limit Free Buffer Pool On Wayland Compositors"
        }
    ],
    "profiles": [
        {
            "name": "Limit Free Buffer Pool On Wayland Compositors",
            "settings": [ { "key": "GLVidHeapReuseRatio", "value": 0 } ]
        }
    ]
}
EOF
        echo "==> wrote NVIDIA profile $NVPROF"
    elif ! grep -q GLVidHeapReuseRatio "$NVPROF"; then
        echo "!! $NVPROF exists; add the GLVidHeapReuseRatio=0 rule for 'niri' by hand (see this script)"
    fi
fi

# GNOME autostart entries lnome shouldn't start (see resources/lnome-autostart-skip).
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
mkdir -p "$AUTOSTART"
grep -v -E '^\s*(#|$)' "$REPO/resources/lnome-autostart-skip" | while read -r id; do
    src="/etc/xdg/autostart/$id.desktop"
    dst="$AUTOSTART/$id.desktop"
    [ -e "$src" ] || continue
    if [ -e "$dst" ] && ! grep -q 'lnome' "$dst"; then
        echo "!! $dst exists (your own override); add NotShowIn=lnome; to it by hand"
        continue
    fi
    if grep -q '^NotShowIn=' "$src"; then
        sed 's/^NotShowIn=\(.*\)$/NotShowIn=\1;lnome;/; s/;;/;/g' "$src" >"$dst"
    else
        sed '/^\[Desktop Entry\]/a NotShowIn=lnome;' "$src" >"$dst"
    fi
done
echo "==> autostart: lnome skips $(grep -l 'NotShowIn=.*lnome' "$AUTOSTART"/*.desktop 2>/dev/null | wc -l) GNOME entries"

CFG="${XDG_CONFIG_HOME:-$HOME/.config}/lnome/config.kdl"
if [ "${1:-}" = "--reset-config" ] && [ -e "$CFG" ]; then
    BAK="$CFG.bak-$(date +%Y%m%d-%H%M%S)"
    mv "$CFG" "$BAK"
    echo "==> moved your config to $BAK; the new default is written on next start"
fi

DESKTOP=/usr/share/wayland-sessions/lnome.desktop
echo
echo "Done. Start lnome:"
echo "  - from a TTY (log out of GNOME first, Ctrl+Alt+F3, log in): lnome-session"
echo "    (or $BIN/lnome-session if ~/.local/lnome/bin is not on your PATH)"
if [ ! -e "$DESKTOP" ]; then
    echo "  - from the GDM gear menu, after running once:"
    echo "      sed \"s|@HOME@|$HOME|\" $REPO/resources/lnome.desktop.in | sudo tee $DESKTOP >/dev/null"
    echo "    (remove it again with: sudo rm $DESKTOP)"
fi
