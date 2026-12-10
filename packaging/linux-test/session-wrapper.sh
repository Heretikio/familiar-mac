#!/bin/bash
# Runs inside dbus-run-session (so DBUS_SESSION_BUS_ADDRESS is the private bus).
# Writes the private bus address to a file, then becomes the headless shell.
set -eu
envfile="${XDG_RUNTIME_DIR}/familiar-test-session.env"
umask 077
{
  echo "DBUS_SESSION_BUS_ADDRESS=${DBUS_SESSION_BUS_ADDRESS}"
  echo "WAYLAND_DISPLAY=familiar-test-0"
} > "${envfile}"
# Apps started by D-Bus activation on the private bus should land on the test display.
/usr/bin/dbus-update-activation-environment XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME WAYLAND_DISPLAY=familiar-test-0 XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=GNOME || true
# The accessibility bus. D-Bus activation of org.a11y.Bus fails on a private
# dbus-daemon under SELinux (the daemon runs as unconfined_dbusd_t and may not
# exec at-spi-bus-launcher), so start the launcher here. It gets its own
# runtime dir so its socket (at-spi/bus) cannot collide with the one that
# belongs to the real user session in /run/user/UID/at-spi.
a11y_rt="${XDG_RUNTIME_DIR}/familiar-test"
mkdir -p "${a11y_rt}"; chmod 700 "${a11y_rt}"
XDG_RUNTIME_DIR="${a11y_rt}" /usr/libexec/at-spi-bus-launcher --launch-immediately &
# The registry daemon. On the accessibility bus it is normally started through
# systemd by dbus-broker; with the private runtime dir that activation fails
# ("unit failed"), so start it here once the launcher owns org.a11y.Bus.
if /usr/bin/gdbus wait --session --timeout 10 org.a11y.Bus; then
  /usr/libexec/at-spi2-registryd &
else
  echo "familiar-test-session: org.a11y.Bus did not appear" >&2
fi
exec /usr/bin/gnome-shell --headless --no-x11 --virtual-monitor 1600x1000 --wayland-display familiar-test-0
