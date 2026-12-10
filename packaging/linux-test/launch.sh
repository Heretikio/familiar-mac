#!/bin/bash
# Starts an app in the Familiar test session as a transient user unit that
# stops together with the session (PartOf), with the session's environment.
#   launch.sh <unit-suffix> <cmd> [args...]      unit: fam-app-<unit-suffix>
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
name="$1"; shift
export XDG_RUNTIME_DIR="/run/user/$(id -u)"
# The real user bus, only to talk to the user's systemd.
export DBUS_SESSION_BUS_ADDRESS="unix:path=${XDG_RUNTIME_DIR}/bus"
exec systemd-run --user --quiet --collect --unit "fam-app-${name}" \
  -p PartOf=familiar-test-session.service -p After=familiar-test-session.service \
  /bin/bash -c '. "$0" && exec "$@"' "${here}/env.sh" "$@"
