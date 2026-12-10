# linux-test: the test session and the live harness tools

Deployed to `~/familiar-desktop/linux-test/` on the test machine (Fedora 44, GNOME 50). The unit itself is `packaging/systemd/familiar-test-session.service`, installed as `~/.config/systemd/user/familiar-test-session.service`: started and stopped by hand, never enabled (it has no `[Install]` section).

| File | What |
|---|---|
| `session-wrapper.sh` | The wrapper the unit runs (byte for byte as installed in `~/familiar-spikes/`): writes the private bus address file, starts the accessibility bus launcher and registry, then becomes the headless shell. |
| `env.sh` | `. env.sh` points a shell at the session: private bus, Wayland display, the unit's private XDG folders. |
| `launch.sh` | `launch.sh <name> <cmd...>` starts an app in the session as the transient unit `fam-app-<name>`, which stops with the session. |
| `atspi.py` | AT-SPI helpers (libatspi through PyGObject). Calls `clear_cache_single()` before reading states; never `set_cache_mask(Cache.NONE)` (it hangs). |
| `drive_fixture.py` | The reference drive of the GTK fixture through AT-SPI and `org.gtk.Actions` directly, without Familiar. |
| `drive_apps.py` | The reference drive of the M1 apps: Text Editor save, Files rename in the scratch folder, Settings panels, Firefox press. |
| `focus_test.py` | Where the keyboard goes after background actions, with one held Mutter RemoteDesktop keyboard. |
| `record_raw.py` | Records an app's AT-SPI tree in AT-SPI's own words (`atspi-raw-1`) for package 1. |
| `wait_app.py`, `dump.py` | Wait for an app on the bus; print a tree for a person. |
| `socket-activation-check.sh` | The installed daemon under systemd socket activation (transient units, a private HOME): `familiar-desktop status` from the installed helper must answer. |
| `bus-restart-check.sh` | Restarts the test session's accessibility bus under a running dev daemon: calls must work again without restarting the daemon. |
| `ff-user.js` | Prefs for the scratch Firefox profile: no first-run pages, no telemetry, no network (a dead local proxy). |

The drivers print one JSON result per line (`{"test", "result", "detail"}`), which `fm-livetest linux` turns into report lines. They never touch the fixture's destructive action, never read a password field's text, and act only on the fixture, on files inside the run's scratch folder and on Settings navigation.
