# Familiar Fixture for Linux (GTK4)

The Linux twin of `crates/fm-fixture`: a GTK4 and libadwaita app in Python (PyGObject, part of Fedora Workstation, nothing to install) whose every control writes what it receives to a JSONL log, so the live suite checks effects without trusting the accessibility tree. Run by `fm-livetest linux` inside the private test session on the test machine (see `docs/LINUX-SPIKES.md`).

- `fixture.py`: the app. Windows "Fixture Form" (Name, Password, Notify switch, Size drop-down, I agree check box, Notes, OK / Cancel / Submit, Open Dialog, an Actions popover menu, a status line) and "Fixture List" (rows activated through the app action `open-row`, also reachable as each row's own `row.open` action); "Fixture Dialog" opens from `app.open-dialog`. App id `io.heretik.FamiliarFixture` (owns its bus name, so `org.gtk.Actions` works); AT-SPI name "Familiar Fixture". `delete-all` is the destructive-named action the policy must refuse.
- `fixlog.py`: the log, the same line format as the Mac fixture (`{"seq","t_ms","event","control","value"}`); passwords log only their length.
- `web/form.html`: the page Firefox opens (scratch profile, `GNOME_ACCESSIBILITY=1`).

```
python3 fixture.py [--log FILE] [--windows form,list] [--selftest]
python3 -m unittest discover -s fixture-gtk      # the log tests, anywhere
```

`--selftest` drives every control in process and checks the log (needs a display: run it in the test session).
