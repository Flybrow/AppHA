#!/bin/sh
# Downloads the latest ha-kiosk release and installs it as a kiosk.
# Usage: curl -fsSL https://raw.githubusercontent.com/Flybrow/AppHA/main/deploy/linux/get.sh | sudo sh -s -- [--with-cog] [user]
# Extra arguments are passed to install.sh.
set -eu

REPO=Flybrow/AppHA

unsupported() {
    echo "$1 not supported. Raspberry Pi: install Raspberry Pi OS 64-bit." >&2
    exit 1
}

# The userland decides which binary runs, not the kernel: Raspberry Pi OS 32-bit
# can boot a 64-bit kernel (`uname -m` = aarch64) with 32-bit libraries.
if command -v dpkg >/dev/null 2>&1; then
    DPKG_ARCH=$(dpkg --print-architecture)
    case "$DPKG_ARCH" in
        arm64) ARCH=aarch64 ;;
        amd64) ARCH=x86_64 ;;
        armhf|armel|i386) unsupported "32-bit OS ($DPKG_ARCH)" ;;
        *) unsupported "Architecture $DPKG_ARCH" ;;
    esac
else
    [ "$(getconf LONG_BIT 2>/dev/null)" = 64 ] || unsupported "32-bit OS"
    case "$(uname -m)" in
        aarch64|arm64) ARCH=aarch64 ;;
        x86_64|amd64) ARCH=x86_64 ;;
        *) unsupported "Architecture $(uname -m)" ;;
    esac
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
URL="https://github.com/$REPO/releases/latest/download/ha-kiosk-linux-$ARCH.tar.gz"
echo "==> Downloading $URL"
curl -fsSL "$URL" | tar -xz -C "$TMP"
sh "$TMP/ha-kiosk/deploy/linux/install.sh" "$TMP/ha-kiosk/ha-kiosk" "$@"
