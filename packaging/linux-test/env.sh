# Source this to point a shell at the Familiar test session (the private
# headless GNOME session of familiar-test-session.service).
#   . ~/familiar-desktop/linux-test/env.sh
# Sets the private session bus and Wayland display from the address file the
# session wrapper writes, and the private XDG folders from the unit itself, so
# apps started from this shell keep their settings and data out of the real
# profile. fm-livetest linux builds the same environment in Rust
# (crates/fm-livetest/src/linux/env.rs).
export XDG_RUNTIME_DIR="/run/user/$(id -u)"
f="${XDG_RUNTIME_DIR}/familiar-test-session.env"
if [ ! -r "$f" ]; then echo "test session not running ($f missing)" >&2; return 1 2>/dev/null || exit 1; fi
set -a; . "$f"; set +a
for kv in $(systemctl --user show -P Environment familiar-test-session.service); do
  case "$kv" in
    XDG_CONFIG_HOME=*|XDG_DATA_HOME=*|XDG_CACHE_HOME=*|XDG_STATE_HOME=*) export "$kv" ;;
  esac
done
unset DISPLAY
export XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=GNOME GDK_BACKEND=wayland MOZ_ENABLE_WAYLAND=1 QT_QPA_PLATFORM=wayland SAL_USE_VCLPLUGIN=gtk3
