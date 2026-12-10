#!/bin/bash
# Live check: the installed daemon under real systemd socket activation (the
# user manager creates the socket and calls listen(), as familiar-desktop.socket
# does), answering the installed helper's `familiar-desktop status`. A private
# HOME under ~/familiar-desktop/sockcheck stands in for the install, so no real
# config, unit file or registration is written; the socket and service are
# transient units (systemd-run), stopped at the end. Not the test session.
#   bash socket-activation-check.sh [<bin-dir>]   (default ~/familiar-desktop/bin)
set -u
bins=${1:-$HOME/familiar-desktop/bin}
dir=$HOME/familiar-desktop/sockcheck
home=$dir/home
inst=$home/.local/lib/familiar
sock=$dir/run/desktop.sock
unit=fm-sockcheck
cleanup() {
  systemctl --user stop "$unit.socket" "$unit.service" >/dev/null 2>&1 || true
  systemctl --user reset-failed "$unit.service" "$unit.socket" >/dev/null 2>&1 || true
  echo "sockcheck: $unit.socket is $(systemctl --user is-active $unit.socket 2>/dev/null), $unit.service is $(systemctl --user is-active $unit.service 2>/dev/null)"
}
trap cleanup EXIT
cleanup >/dev/null
rm -rf "$dir"
mkdir -p "$inst" "$dir/run"
chmod 700 "$dir/run"
cp "$bins/familiar-desktop" "$bins/familiar-desktop-app" "$inst/"
systemd-run --user --quiet --unit="$unit" \
  --socket-property=ListenStream="$sock" --socket-property=SocketMode=0600 \
  -p Environment=HOME="$home" -p Environment=FAMILIAR_MAC_SOCK="$sock" \
  "$inst/familiar-desktop-app" || { echo "sockcheck: systemd-run failed"; exit 2; }
echo "sockcheck: $unit.socket is $(systemctl --user is-active $unit.socket) (systemd listens; the daemon starts on the first connection)"
echo "--- familiar-desktop status (installed helper, private HOME)"
HOME="$home" FAMILIAR_MAC_SOCK="$sock" "$inst/familiar-desktop" status; rc=$?
echo "--- status exit $rc"
echo "--- daemon journal"
journalctl --user -u "$unit.service" --no-pager -n 20 -o cat 2>/dev/null | sed 's/^/  /'
exit $rc
