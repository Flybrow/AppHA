#!/bin/sh
# Runs the kiosk in cage and exits with the kiosk's exit code (ExecStart).
# cage < 0.2 (Debian 12 Bookworm ships 0.1.4) always exits 0: systemd's
# Restart=on-failure would then miss crashes and restart requests (exit 75,
# e.g. rotation change) and leave the screen black.
# Owned by root on purpose: the kiosk user can replace its own binary.
# Usage: session.sh <ha-kiosk arguments...>
STATUS=$(mktemp) || exit 1
export HA_KIOSK_STATUS="$STATUS"

# Background job: its stdin would be /dev/null, cage gets the tty through fd 3.
exec 3<&0
# shellcheck disable=SC2016 # expanded by the inner shell
/usr/bin/cage -d -- /bin/sh -c '"$@"; code=$?; echo "$code" > "$HA_KIOSK_STATUS"; exit "$code"' \
    sh /usr/local/bin/ha-kiosk "$@" 0<&3 3<&- &
pid=$!
exec 3<&-

# systemctl stop: pass it on to cage, which closes the kiosk.
trap 'kill -TERM "$pid" 2>/dev/null' TERM INT HUP
code=0
while :; do
    wait "$pid"
    code=$?
    kill -0 "$pid" 2>/dev/null || break   # wait interrupted by the trap
done

[ "$code" = 0 ] && [ -s "$STATUS" ] && code=$(cat "$STATUS")
rm -f "$STATUS"
exit "$code"
