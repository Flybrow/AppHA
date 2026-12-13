#!/bin/sh
# Installs ha-kiosk as a kiosk on a Linux distribution without a desktop.
# Usage: sudo ./install.sh [--with-cog] <ha-kiosk binary> [user]
#   --with-cog  also install cog (external browser, a second WebKit engine)
set -eu

usage() { echo "usage: sudo ./install.sh [--with-cog] <ha-kiosk binary> [user]"; }
die() { echo "Error: $*" >&2; exit 1; }
warn() { echo "Warning: $*" >&2; }

WITH_COG=0
BIN=
KIOSK_USER=
for arg do
    case "$arg" in
        --with-cog) WITH_COG=1 ;;
        -h|--help) usage; exit 0 ;;
        -*) usage >&2; exit 2 ;;
        *)
            if [ -z "$BIN" ]; then BIN=$arg
            elif [ -z "$KIOSK_USER" ]; then KIOSK_USER=$arg
            else usage >&2; exit 2
            fi ;;
    esac
done
[ -n "$BIN" ] || { usage >&2; exit 2; }
[ -f "$BIN" ] || die "$BIN: no such file"
KIOSK_USER=${KIOSK_USER:-${SUDO_USER:-kiosk}}
HERE=$(dirname "$0")
CONF_DIR=/etc/ha-kiosk
CONF=$CONF_DIR/config.toml

# The kiosk user owns /etc/ha-kiosk: never follow a link planted there (chown as root).
no_symlinks() {
    for p in "$CONF_DIR" "$CONF"; do
        if [ -L "$p" ]; then die "$p is a symbolic link: remove it and run the installer again."; fi
    done
}
no_symlinks

# An existing external cog configuration keeps its browser installed.
if [ -f "$CONF" ] \
    && grep -Eq '^[[:space:]]*browser[[:space:]]*=[[:space:]]*"external"' "$CONF" \
    && grep -Eq '^[[:space:]]*command[[:space:]]*=.*cog' "$CONF"; then
    WITH_COG=1
fi

# Package names: cage, WebKitGTK 4.1 runtime, wlr-randr, cog.
if command -v apt-get >/dev/null; then PM=apt-get WEBKIT=libwebkit2gtk-4.1-0
elif command -v dnf >/dev/null; then PM=dnf WEBKIT=webkit2gtk4.1
elif command -v pacman >/dev/null; then PM=pacman WEBKIT=webkit2gtk-4.1
elif command -v apk >/dev/null; then PM=apk WEBKIT=webkit2gtk-4.1
elif command -v zypper >/dev/null; then PM=zypper WEBKIT=libwebkit2gtk-4_1-0
else PM='' WEBKIT=''
fi

pkg() {
    case "$PM" in
        apt-get) apt-get install -y "$1" ;;
        dnf) dnf install -y "$1" ;;
        pacman) pacman -S --needed --noconfirm "$1" ;;
        apk) apk add "$1" ;;
        zypper) zypper --non-interactive install "$1" ;;
    esac
}

echo "==> Packages"
if [ -z "$PM" ]; then
    warn "unknown package manager: install cage, WebKitGTK 4.1 and wlr-randr manually."
else
    if [ "$PM" = apt-get ]; then apt-get update || warn "apt-get update failed"; fi
    # Required: compositor, and the libraries the binary links to.
    pkg cage || die "could not install cage"
    pkg "$WEBKIT" || die "could not install $WEBKIT (WebKitGTK 4.1)"
    # Optional: screen rotation.
    pkg wlr-randr || warn "could not install wlr-randr: screen rotation will not work"
    if [ "$WITH_COG" = 1 ]; then
        pkg cog || warn "could not install cog (external browser)"
    fi
fi
[ -x /usr/bin/cage ] || die "/usr/bin/cage not found (used by the service)"

id "$KIOSK_USER" >/dev/null 2>&1 || useradd -m -G video,input,render "$KIOSK_USER"
usermod -aG video,input "$KIOSK_USER" || true
KIOSK_GROUP=$(id -gn "$KIOSK_USER")

echo "==> Binary"
"$BIN" --version >/dev/null \
    || die "$BIN does not run (wrong architecture or missing libraries? check: ldd $BIN)"
# /opt/ha-kiosk belongs to the kiosk user: it can update itself (no root).
install -d -o "$KIOSK_USER" -g "$KIOSK_GROUP" -m 0755 /opt/ha-kiosk
install -m 0755 -o "$KIOSK_USER" "$BIN" /opt/ha-kiosk/ha-kiosk
rm -f /usr/local/bin/ha-kiosk
ln -s /opt/ha-kiosk/ha-kiosk /usr/local/bin/ha-kiosk

# Owned by root on purpose: the kiosk user can replace its own binary.
install -d -m 0755 /usr/local/lib/ha-kiosk
install -m 0755 -o root -g root "$HERE/touch-rotation.sh" /usr/local/lib/ha-kiosk/touch-rotation.sh
install -m 0755 -o root -g root "$HERE/session.sh" /usr/local/lib/ha-kiosk/session.sh
# Version of these deploy files: the supervisor warns when its binary is newer.
install -m 0644 -o root -g root "$HERE/DEPLOY_VERSION" /usr/local/lib/ha-kiosk/deploy-version

echo "==> journald (50 MB max, spares the SD card)"
install -d -m 0755 /etc/systemd/journald.conf.d
printf '[Journal]\nSystemMaxUse=50M\n' > /etc/systemd/journald.conf.d/ha-kiosk.conf
chmod 0644 /etc/systemd/journald.conf.d/ha-kiosk.conf
systemctl restart systemd-journald || true

echo "==> systemd service"
sed -e "s/%KIOSK_USER%/$KIOSK_USER/" -e "s/%KIOSK_UID%/$(id -u "$KIOSK_USER")/" \
    "$HERE/ha-kiosk.service" > /etc/systemd/system/ha-kiosk.service
systemctl disable getty@tty1.service 2>/dev/null || true
# Old update timer (root): replaced by the supervisor's own updates.
systemctl disable --now ha-kiosk-update.timer 2>/dev/null || true
rm -f /etc/systemd/system/ha-kiosk-update.service /etc/systemd/system/ha-kiosk-update.timer
systemctl daemon-reload
# Autostart, unless an existing configuration turned it off.
if ! { [ -f "$CONF" ] && grep -Eq '^[[:space:]]*autostart[[:space:]]*=[[:space:]]*false' "$CONF"; }; then
    systemctl enable ha-kiosk.service
fi

echo "==> Configuration"
no_symlinks
# Directory owned by the kiosk user: atomic saves create a temporary file there.
install -d -o "$KIOSK_USER" -g "$KIOSK_GROUP" -m 0700 "$CONF_DIR"
EXAMPLE_CONF=0
if [ ! -f "$CONF" ]; then
    # Interactive wizard when a terminal is available (including via curl | sh).
    # Runs the root-owned source binary, not /usr/local/bin/ha-kiosk (kiosk user's).
    if [ -r /dev/tty ] && [ -w /dev/tty ]; then
        echo "==> Configuration wizard"
        # Ctrl-C stops the wizard, not the installer (a handler, unlike '', is not inherited).
        trap : INT
        "$BIN" --config "$CONF" setup </dev/tty >/dev/tty || warn "configuration wizard interrupted or failed"
        trap - INT
    fi
    no_symlinks
    if [ ! -f "$CONF" ]; then
        install -m 0600 "$HERE/../../config.example.toml" "$CONF"
        EXAMPLE_CONF=1
    fi
fi
no_symlinks
# Writable by the kiosk user (settings screen), unreadable by others (token).
chown -h "$KIOSK_USER:$KIOSK_GROUP" "$CONF"
chmod 0600 "$CONF"

# A desktop on tty1/tty7 fights cage for the display.
DM=$(systemctl is-enabled display-manager.service 2>/dev/null || true)
if { [ "$DM" = enabled ] || [ "$DM" = alias ]; } && [ "$(systemctl get-default)" = graphical.target ]; then
    warn "a desktop (display manager) starts at boot and conflicts with the kiosk. Boot without it:"
    echo "    sudo raspi-config nonint do_boot_behaviour B1   (Raspberry Pi OS)" >&2
    echo "    sudo systemctl set-default multi-user.target    (other systems)" >&2
fi

# A reinstall replaces the binary: restart a running kiosk so it takes effect.
if systemctl is-active --quiet ha-kiosk.service; then
    if systemctl try-restart ha-kiosk.service; then
        echo "Done. The kiosk was restarted."
    else
        warn "restart failed, see: journalctl -t ha-kiosk -e"
    fi
else
    echo "Done. Start: sudo systemctl start ha-kiosk (or reboot)"
fi
echo "Reconfigure: ha-kiosk setup (as $KIOSK_USER)"
echo "Logs: journalctl -t ha-kiosk -f"
echo "Updates: automatic every 6 h, or manually: ha-kiosk update (as $KIOSK_USER)"
if [ "$EXAMPLE_CONF" = 1 ]; then
    echo
    warn "no configuration entered: the example $CONF was installed."
    echo "    Edit it before starting the kiosk: ha-kiosk setup (as $KIOSK_USER)" >&2
fi
