# Familiar on Linux: live results on the test machine

What has been run live on the test machine (Fedora 44, GNOME Shell and Mutter 50.1, GTK 4.22.3, at-spi2-core 2.60.1, Firefox 150, Python 3.14 with PyGObject 3.56) inside the private headless test session, and what it showed. Carried over from the M0 spike notes (`design/LINUX-SPIKES-2026-12-08.md` in the notes folder, with the full method and raw rows) and extended by the package 5 runs of `fm-livetest linux` (2026-12-09).

Result words: **yes** means the call was made and the effect was read back (fixture log, file on disk, AT-SPI state). **no** means the call was made and nothing happened (several of these return success). **open** means not run yet, with the reason.

## How to run it

```
scripts/build-linux.sh                                   # on the Mac: static musl binaries
scp target/linux/x86_64/* $HOST:familiar-desktop/bin/
scp packaging/linux-test/* $HOST:familiar-desktop/linux-test/
scp -r fixture-gtk/fixture.py fixture-gtk/fixlog.py fixture-gtk/web $HOST:familiar-desktop/fixture-gtk/
ssh $HOST familiar-desktop/bin/fm-livetest linux [--apps] [--record] [--focus]
```

Each run starts `familiar-test-session.service` (never enabled), runs, stops it, and compares listening sockets and processes with the state before the run. Logs, recordings and scratch files go to `~/familiar-desktop/runs/<UTC time>/`. `fm-livetest linux session start|stop|status` starts or stops the session by hand.

## The test session

| Item | Result |
|---|---|
| Unit and wrapper | `packaging/systemd/familiar-test-session.service` and `packaging/linux-test/session-wrapper.sh`, byte for byte as installed on the test machine (private XDG folders under `~/familiar-spikes/xdg`; the wrapper starts the accessibility bus launcher and registry itself because SELinux blocks their D-Bus activation on the private bus). |
| Start, stop | **yes**. Stop takes about 0.2 s; every `fam-app-*` unit (PartOf the session) stops with it; nothing of the test is left running. |
| Overview | The shell starts in its overview **and returns to it when the last window closes**; the harness sets `OverviewActive = false` after start and after restarting the fixture. Typed keys go to the overview search otherwise. |
| Ports | **No TCP listener at any time.** Two apps bind UDP on their own: Files starts `wsdd` (WS-Discovery, LAN multicast on UDP 3702) and Firefox opens client sockets. Fixed in the test profile only: `org.gnome.system.wsdd display-mode = 'disabled'` in the session's private dconf (the real profile keeps `'merged'`, checked before and after), and Firefox prefs that send every request to a dead local proxy (`packaging/linux-test/ff-user.js`). With both, nothing is bound during or after a run. |
| Real profile | Untouched: the session's settings live in its private dconf; `toolkit-accessibility` stays `false`. |

## Reach per app and route (GTK 4.22 unless named)

| Route | Result | Where |
|---|---|---|
| Read the tree; windows as direct children of the app | **yes**; every GTK4 top-level, dialogs included, has role `filler` | fixture, Text Editor, Files, Settings |
| Menu item names through `labelled-by` | **yes** (names are empty without it) | fixture popover |
| Set text (`EditableText.SetTextContents`), read back | **yes** | fixture Name; Files rename field |
| Insert at the caret (`Text.SetCaretOffset` + `InsertText`) | **yes** | fixture Notes, Text Editor |
| Press a button (`click`) | **yes** | everywhere |
| Toggle a switch (`toggle`) | **yes**; the `checked` state reads back about 0.2 to 0.5 s later, so read back with a settle time | fixture Notify |
| Toggle a **check box** | **no route**: the GTK4 check box has the Action interface with **zero actions** | fixture I agree |
| Pick a **drop-down** item | **no route**: the popover's list selects the row (`SelectChild` true) but the drop-down never commits it | fixture Size |
| Select a list row (`Selection.SelectChild`) | **yes** | fixture list, Files table |
| Activate a row through a widget action (`row.open`) | **yes**: rows with their own widget actions list them over AT-SPI. Rows without one have no route (spike 2). | fixture list |
| Window GTK action over AT-SPI (`win.*`, `window.*`, `page.*`, `view.*`) | **yes**. App actions (`app.*`) are **not** listed over AT-SPI; they are reached through `org.gtk.Actions`. | fixture `win.reset-form`, Text Editor `page.save`, Files `view.rename` |
| `org.gtk.Actions` `DescribeAll` / `Activate` (also with a parameter) | **yes**; `DescribeAll` gives the enabled state (the fixture's disabled item reads disabled) | fixture, Settings `launch-panel` |
| A dialog opened by an action | **yes**: a new top-level (`filler`) appears and goes again when answered | fixture dialog |
| Password field | Text shows as bullets (7 characters, plaintext never visible); the fixture logs only the length | fixture |
| Settings: which panel is open | Only the **selected sidebar button** says it ("Privacy & Security", "Appearance"); the window title is always "Settings". The GNOME 50 panel is "Privacy & Security" (one panel). | Settings |
| Firefox (scratch profile, `GNOME_ACCESSIBILITY=1`) | Press **yes** (status read back); text entry **no** (returns true, field stays empty) | fixture page |

## The Linux M1 sentence, reference path (AT-SPI and D-Bus directly, no Familiar)

| Part | Result |
|---|---|
| Write and save a document in Text Editor through actions | **yes**: insert at the caret, then `page.save` over AT-SPI; the words are on disk. The note is opened from the scratch folder, so no file chooser (a portal dialog, which Familiar refuses) appears. |
| Rename a file in Files, inside a scratch folder | **yes**: `SelectChild` on the file table, `view.rename`, set the name, press Rename; no keys. Checked on disk. |
| Complete the fixture form | **yes** for name, notes, OK, switch, list row, dialog; **no route** for the check box and the drop-down (above). |
| Refused by the Settings Privacy panel, a password field and a destructive action name | Policy, so only through Familiar (package 3). The reference path never calls the fixture's `delete-all` and checks the log never shows it. |

## Through Familiar (the real daemon and helper)

| Part | Result |
|---|---|
| Helper `familiar-desktop --version` on the test machine | **yes** |
| Fixture form, refusals, M1 sentence through `familiar-desktop mcp` | **open**: written in `crates/fm-livetest/src/linux/familiar.rs`; skipped while the daemon is the scaffold stub (package 3). It runs as soon as `familiar-desktop-app` binds its socket. |
| `fm-atspi-record` snapshots (`fm_ax_api` format) | **open**: skipped while it is the scaffold stub (package 1). Raw AT-SPI trees of the fixture, Text Editor, Files, Settings and Firefox are recorded with `packaging/linux-test/record_raw.py` (`--record`). |

## Focus after background actions (spike 6 open item)

One Mutter RemoteDesktop session holds a keyboard on the seat (no `--unsafe-mode`). A standalone Text Editor opens last and takes the keyboard; after each background action on the fixture one letter is typed (`fm-livetest linux --focus`).

| Background action on the fixture | Keyboard after it |
|---|---|
| Press, set text, toggle, select a row, `row.open`, `win.reset-form`, `org.gtk.Actions` | **stays** in Text Editor; no focus events |
| Open and close a popover menu | **stays**, but the fixture window reports `active` and its menu items `focused` while the popover is open, and the shell's own window takes focus for a moment |
| A dialog opened by an app action | **moves**: the dialog takes the keyboard |

Also found: a key press made just before a window maps makes the shell refuse that window focus (focus-stealing prevention), so the keyboard session is started after the window is up.

## Still open

| # | What | Why |
|---|---|---|
| 8 | Screenshot portal | Needs a person to click the consent dialog once; runs only with a person present. |
| 9 | Flatpak identity | No Flatpak app on the test machine. |
| | Chromium, Electron, Qt | None installed on the test machine (no package installs). |
| | Firefox text entry by another route | Not investigated (WebDriver BiDi or take-over). |
| | A shared desktop (a person logged in) | The headless seat may be part of the Firefox text and focus results. |
