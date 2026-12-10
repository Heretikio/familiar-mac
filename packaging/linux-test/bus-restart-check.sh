#!/bin/bash
# Live check: the daemon keeps working after the accessibility bus restarts,
# with no daemon restart. Starts the test unit (familiar-test-session.service),
# runs a dev daemon on a private socket and HOME, kills only the test
# session's at-spi-bus-launcher (with its bus) and registry, starts new ones,
# calls desktop_context before, during and after, and stops everything again.
#   bash bus-restart-check.sh [<bin-dir>]   (default ~/familiar-desktop/bin)
set -u
unit=familiar-test-session.service
bin=${1:-$HOME/familiar-desktop/bin}
work=$(mktemp -d "$HOME/familiar-desktop/busrestart.XXXXXX")
sock=$work/d.sock
extra=()
dpid=
kill_tree() { for c in $(pgrep -P "$1" 2>/dev/null); do kill "$c" 2>/dev/null; done; kill "$1" 2>/dev/null; }
cleanup() {
  [ -n "$dpid" ] && kill "$dpid" 2>/dev/null
  for p in "${extra[@]}"; do kill_tree "$p"; done
  systemctl --user stop "$unit" >/dev/null 2>&1
  sleep 0.5
  for p in "${extra[@]}"; do kill -9 "$p" 2>/dev/null; done
  echo "busrestart: $unit is $(systemctl --user is-active $unit 2>/dev/null)"
  rm -rf "$work"
}
trap cleanup EXIT
systemctl --user start "$unit" || exit 3
envf="/run/user/$(id -u)/familiar-test-session.env"
for i in $(seq 50); do [ -r "$envf" ] && break; sleep 0.2; done
. "$HOME/familiar-desktop/linux-test/env.sh" || exit 3
gdbus wait --session --timeout 15 org.a11y.Bus || { echo "no org.a11y.Bus"; exit 3; }
sleep 2
HOME=$work FAMILIAR_MAC_SOCK=$sock "$bin/familiar-desktop-app" >"$work/daemon.out" 2>&1 &
dpid=$!
sleep 1
call() { HOME=$work FAMILIAR_MAC_SOCK=$sock FAMILIAR_MAC_START_WAIT_MS=2000 "$bin/familiar-desktop" call desktop_context '{}' 2>&1 | head -3 | cut -c1-200; }
echo "--- before the restart"; call
cgpath=$(sed -n 's/^0:://p' "/proc/$(systemctl --user show -P MainPID "$unit")/cgroup")
killed=0
for p in $(cat "/sys/fs/cgroup$cgpath/cgroup.procs"); do
  case "$(cat /proc/$p/comm 2>/dev/null)" in
    at-spi-bus-laun|at-spi2-registr) kill_tree "$p"; killed=$((killed+1)) ;;
  esac
done
echo "--- killed $killed accessibility processes of the test session"
sleep 1
echo "--- while the bus is down"; call
XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR/familiar-test" /usr/libexec/at-spi-bus-launcher --launch-immediately >/dev/null 2>&1 &
extra+=($!)
gdbus wait --session --timeout 10 org.a11y.Bus && { /usr/libexec/at-spi2-registryd >/dev/null 2>&1 & extra+=($!); }
sleep 6
echo "--- after the restart (no daemon restart)"; call
echo "--- daemon log"; tail -n 8 "$work/daemon.out" | cut -c1-200
