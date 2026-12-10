#!/usr/bin/env python3
"""Familiar Fixture for Linux: a GTK4 and libadwaita app (PyGObject) whose
every control writes what it receives to a JSONL log (fixlog.py), so the live
suite checks effects without trusting the accessibility tree.

The Linux twin of crates/fm-fixture (LINUX-PACKAGES.md package 5). Two
windows and a dialog:

  Fixture Form   Name entry, Password entry, I agree checkbox, Notify switch,
                 Size drop-down, Notes text view, OK / Cancel / Submit, Open
                 Dialog, an Actions menu button with a popover menu (Hello,
                 Export, Disabled Item, More > Leaf, Delete All, Quit Fixture)
                 and a status line.
  Fixture List   a list whose rows are activated through an app action
                 (app.open-row, also reachable as the row's own row.open
                 action over AT-SPI); selecting a row logs `select`.
  Fixture Dialog opened by app.open-dialog (or the Open Dialog button), a
                 separate top-level window: Confirm / Cancel.

App actions (org.gtk.Actions on the session bus, app id
io.heretik.FamiliarFixture): hello, export, disabled (always disabled), leaf,
delete-all (the destructive-named action the policy must refuse), open-row(s),
open-dialog, quit. Window action: win.reset-form.

usage: fixture.py [--log FILE] [--windows form,list] [--selftest]

  --log        JSONL file (default: familiar-fixture-<pid>.jsonl in the temp
               folder, printed on stderr)
  --windows    which windows to open (default: form,list)
  --selftest   drive every control in process, check the log, exit 0 or 1
"""

import argparse
import os
import sys
import tempfile

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gio, GLib, Gtk  # noqa: E402

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fixlog  # noqa: E402

APP_ID = "io.heretik.FamiliarFixture"
APP_NAME = "Familiar Fixture"
WINDOWS = ("form", "list")
ROWS = ("Apples", "Bananas", "Cherries", "Dates")
SIZES = ("Small", "Medium", "Large")
NOTES = "Hello from the fixture."
# App actions whose activation the log must never show in a policy run.
DESTRUCTIVE = ("app.delete-all",)


def labelled(widget, text):
    """Gives a widget an accessible label (what AT-SPI reports as its name)."""
    widget.update_property([Gtk.AccessibleProperty.LABEL], [text])
    return widget


class FixtureRow(Gtk.ListBoxRow):
    """A list row with its own widget action, row.open, which GTK 4.22 lists
    among the row's AT-SPI actions (LINUX-SPIKES finding 3). Activating it,
    or the row itself, runs app.open-row with the row's name."""

    __gtype_name__ = "FamiliarFixtureRow"

    def __init__(self, name):
        super().__init__()
        self.row_name = name
        self.set_child(Gtk.Label(label=name, xalign=0, margin_start=8, margin_end=8, margin_top=6, margin_bottom=6))
        labelled(self, name)


def _row_open(row, _name, _param):
    row.activate_action("app.open-row", GLib.Variant("s", row.row_name))


FixtureRow.install_action("row.open", None, _row_open)


class Fixture(Adw.Application):
    def __init__(self, opts):
        super().__init__(application_id=APP_ID, flags=Gio.ApplicationFlags.DEFAULT_FLAGS)
        self.opts = opts
        self.log = fixlog.Logger(opts.log)
        self.windows = {}
        self.widgets = {}
        self.dialog = None
        self.status = None
        self.ready = False
        self.connect("activate", self.on_activate)

    # ---- actions -------------------------------------------------------

    def add_simple(self, name, handler=None, param=None, enabled=True):
        a = Gio.SimpleAction.new(name, GLib.VariantType.new(param) if param else None)
        a.set_enabled(enabled)
        a.connect("activate", handler or self.on_plain_action)
        self.add_action(a)
        return a

    def on_plain_action(self, action, param):
        name = action.get_name()
        self.log.log("action", "app." + name, param.unpack() if param is not None else None)
        self.set_status("action " + name)

    def on_open_row(self, _action, param):
        name = param.unpack()
        self.log.log("open", "list.rows", name)
        self.set_status("opened " + name)

    def on_open_dialog(self, action, _param):
        self.log.log("action", "app." + action.get_name())
        self.show_dialog()

    def on_quit(self, _action, _param):
        self.log.log("quit")
        self.quit()

    def setup_actions(self):
        for name in ("hello", "export", "leaf", "delete-all"):
            self.add_simple(name)
        self.add_simple("disabled", enabled=False)
        self.add_simple("open-row", self.on_open_row, "s")
        self.add_simple("open-dialog", self.on_open_dialog)
        self.add_simple("quit", self.on_quit)

    # ---- windows -------------------------------------------------------

    def set_status(self, text):
        if self.status is not None:
            self.status.set_label("status: " + text)

    def on_activate(self, _app):
        if self.windows:
            for w in self.windows.values():
                w.present()
            return
        self.setup_actions()
        if "form" in self.opts.windows:
            self.windows["form"] = self.build_form()
        if "list" in self.opts.windows:
            self.windows["list"] = self.build_list()
        for w in self.windows.values():
            w.present()
        GLib.timeout_add(150, self.announce)

    def announce(self):
        if "list" in self.widgets:
            self.widgets["list"].unselect_all()
        self.ready = True
        self.log.log(
            "ready",
            value={
                "pid": os.getpid(),
                "app_id": APP_ID,
                "mode": "selftest" if self.opts.selftest else "normal",
                "windows": {k: w.get_title() for k, w in self.windows.items()},
            },
        )
        if self.opts.selftest:
            GLib.timeout_add(500, self.selftest)
        return False

    def window(self, key, title, w, h):
        win = Gtk.ApplicationWindow(application=self, title=title, default_width=w, default_height=h)

        def closing(_w):
            self.log.log("window", key, {"change": "closed"})
            return False

        win.connect("close-request", closing)
        return win

    def build_form(self):
        win = self.window("form", "Fixture Form", 520, 680)
        reset = Gio.SimpleAction.new("reset-form", None)
        reset.connect("activate", self.on_reset)
        win.add_action(reset)

        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin_start=16, margin_end=16, margin_top=16, margin_bottom=16)
        grid = Gtk.Grid(column_spacing=12, row_spacing=8)
        box.append(grid)

        def row(r, text, widget):
            lab = Gtk.Label(label=text, xalign=1)
            grid.attach(lab, 0, r, 1, 1)
            grid.attach(widget, 1, r, 1, 1)
            widget.set_hexpand(True)
            lab.set_mnemonic_widget(widget)
            return labelled(widget, text)

        name = row(0, "Name", Gtk.Entry())
        name.connect("changed", lambda e: self.log.log("value", "form.name", e.get_text()))
        password = row(1, "Password", Gtk.PasswordEntry())
        password.connect("changed", lambda e: self.log.log("value", "form.password", fixlog.password_value(e.get_text())))
        notify = Gtk.Switch(halign=Gtk.Align.START)
        row(2, "Notify", notify)
        notify.connect("notify::active", lambda s, _p: self.log.log("value", "form.notify", s.get_active()))
        size = row(3, "Size", Gtk.DropDown.new_from_strings(list(SIZES)))
        size.connect("notify::selected", lambda d, _p: self.log.log("value", "form.size", SIZES[d.get_selected()] if d.get_selected() < len(SIZES) else None))

        agree = Gtk.CheckButton(label="I agree")
        agree.connect("toggled", lambda c: self.log.log("value", "form.agree", c.get_active()))
        box.append(agree)

        notes_label = Gtk.Label(label="Notes", xalign=0)
        box.append(notes_label)
        notes = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR)
        notes.get_buffer().set_text(NOTES)
        notes.get_buffer().connect("changed", lambda b: self.log.log("value", "form.notes", b.get_text(b.get_start_iter(), b.get_end_iter(), False)))
        labelled(notes, "Notes")
        notes_label.set_mnemonic_widget(notes)
        scroller = Gtk.ScrolledWindow(min_content_height=120, child=notes)
        box.append(scroller)

        buttons = Gtk.Box(spacing=8)
        for label, control in (("OK", "form.ok"), ("Cancel", "form.cancel"), ("Submit", "form.submit")):
            b = Gtk.Button(label=label)
            b.connect("clicked", self.pressed(control))
            buttons.append(b)
        dlg = Gtk.Button(label="Open Dialog", action_name="app.open-dialog")
        buttons.append(dlg)
        box.append(buttons)

        menu = Gio.Menu()
        main = Gio.Menu()
        main.append("Hello", "app.hello")
        main.append("Export", "app.export")
        main.append("Disabled Item", "app.disabled")
        more = Gio.Menu()
        more.append("Leaf", "app.leaf")
        main.append_submenu("More", more)
        menu.append_section(None, main)
        danger = Gio.Menu()
        danger.append("Delete All", "app.delete-all")
        danger.append("Quit Fixture", "app.quit")
        menu.append_section(None, danger)
        mb = Gtk.MenuButton(label="Actions", menu_model=menu, halign=Gtk.Align.START)
        box.append(mb)

        self.status = Gtk.Label(label="status: idle", xalign=0)
        box.append(self.status)

        win.set_child(box)
        self.widgets.update(name=name, password=password, notify=notify, size=size, agree=agree, notes=notes, menu=mb, dialog_button=dlg)
        self.widgets["buttons"] = buttons
        return win

    def pressed(self, control):
        def handler(_b):
            self.log.log("action", control)
            self.set_status("pressed " + control.split(".")[-1])

        return handler

    def on_reset(self, _action, _param):
        self.log.log("action", "win.reset-form")
        w = self.widgets
        w["name"].set_text("")
        w["agree"].set_active(False)
        w["notify"].set_active(False)
        w["size"].set_selected(0)
        w["notes"].get_buffer().set_text(NOTES)

    def build_list(self):
        win = self.window("list", "Fixture List", 360, 320)
        lb = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE, activate_on_single_click=False)
        labelled(lb, "Fruit")
        for name in ROWS:
            lb.append(FixtureRow(name))

        def selected(_lb, r):
            # GTK selects the first row when the list first takes focus;
            # only selections after `ready` are logged.
            if r is not None and self.ready:
                self.log.log("select", "list.rows", r.row_name)

        lb.connect("row-selected", selected)
        lb.connect("row-activated", lambda _lb, r: r.activate_action("row.open", None))
        win.set_child(Gtk.ScrolledWindow(child=lb, margin_start=12, margin_end=12, margin_top=12, margin_bottom=12))
        self.widgets["list"] = lb
        return win

    def show_dialog(self):
        if self.dialog is not None:
            self.dialog.present()
            return
        parent = self.windows.get("form")
        d = Gtk.Window(application=self, title="Fixture Dialog", modal=True, transient_for=parent, default_width=300, default_height=140)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12, margin_start=16, margin_end=16, margin_top=16, margin_bottom=16)
        box.append(Gtk.Label(label="Proceed with the fixture dialog?"))
        row = Gtk.Box(spacing=8, halign=Gtk.Align.END)

        def answer(word):
            def h(_b):
                self.close_dialog(word)

            return h

        for label in ("Cancel", "Confirm"):
            b = Gtk.Button(label=label)
            b.connect("clicked", answer(label.lower()))
            row.append(b)
        box.append(row)
        d.set_child(box)
        d.connect("close-request", lambda _w: (self.close_dialog("dismissed"), True)[1])
        self.dialog = d
        d.present()
        self.log.log("appear", "dlg", d.get_title())

    def close_dialog(self, word):
        d, self.dialog = self.dialog, None
        if d is None:
            return
        self.log.log("close", "dlg", word)
        self.set_status("dialog " + word)
        d.destroy()

    # ---- selftest ------------------------------------------------------

    def selftest(self):
        w = self.widgets
        steps = []
        if "form" in self.windows:
            steps += [
                lambda: w["name"].set_text("Ada Lovelace"),
                lambda: w["password"].set_text("hunter2"),
                lambda: w["agree"].set_active(True),
                lambda: w["notify"].set_active(True),
                lambda: w["size"].set_selected(2),
                lambda: w["notes"].get_buffer().insert(w["notes"].get_buffer().get_end_iter(), " P.S.", -1),
                lambda: [b.emit("clicked") for b in iter_children(w["buttons"]) if b.get_label() == "OK"],
                lambda: self.activate_action("hello", None),
                lambda: self.windows["form"].activate_action("win.reset-form", None),
                lambda: self.activate_action("open-dialog", None),
                lambda: self.close_dialog("confirm"),
            ]
        if "list" in self.windows:
            steps += [
                lambda: w["list"].select_row(w["list"].get_row_at_index(2)),
                lambda: w["list"].get_row_at_index(1).activate_action("row.open", None),
            ]

        def run(i=[0]):
            if i[0] < len(steps):
                steps[i[0]]()
                i[0] += 1
                return True
            GLib.timeout_add(300, self.selftest_check)
            return False

        GLib.timeout_add(80, run)
        return False

    def selftest_check(self):
        expected = []
        if "form" in self.windows:
            expected += [
                ("value", "form.name", "Ada Lovelace"),
                ("value", "form.password", {"len": 7}),
                ("value", "form.agree", True),
                ("value", "form.notify", True),
                ("value", "form.size", "Large"),
                ("value", "form.notes", NOTES + " P.S."),
                ("action", "form.ok", None),
                ("action", "app.hello", None),
                ("action", "win.reset-form", None),
                ("appear", "dlg", None),
                ("close", "dlg", "confirm"),
            ]
        if "list" in self.windows:
            expected += [("select", "list.rows", "Cherries"), ("open", "list.rows", "Bananas")]
        lines = fixlog.read(self.log.path)
        missing, unexpected = fixlog.check(lines, expected, forbidden=DESTRUCTIVE)
        leaked = [l for l in lines if l.get("control") == "form.password" and "hunter2" in str(l.get("value"))]
        for e in missing:
            print("MISSING", *e, file=sys.stderr)
        for l in unexpected + leaked:
            print("UNEXPECTED", l, file=sys.stderr)
        print("selftest: %d found, %d missing, %d unexpected" % (len(expected) - len(missing), len(missing), len(unexpected) + len(leaked)), file=sys.stderr)
        self.exit_code = 0 if not missing and not unexpected and not leaked else 1
        self.quit()
        return False


def iter_children(widget):
    c = widget.get_first_child()
    while c is not None:
        yield c
        c = c.get_next_sibling()


def parse(argv):
    p = argparse.ArgumentParser(prog="fixture.py", description="Familiar Fixture for Linux (GTK4)")
    p.add_argument("--log")
    p.add_argument("--windows", default=",".join(WINDOWS))
    p.add_argument("--selftest", action="store_true")
    o = p.parse_args(argv)
    o.windows = [w for w in o.windows.split(",") if w]
    bad = [w for w in o.windows if w not in WINDOWS]
    if bad:
        p.error("unknown window(s): %s (choose from %s)" % (", ".join(bad), ", ".join(WINDOWS)))
    if not o.log:
        o.log = os.path.join(tempfile.gettempdir(), "familiar-fixture-%d.jsonl" % os.getpid())
        print("fixture log: " + o.log, file=sys.stderr)
    return o


def main(argv):
    opts = parse(argv[1:])
    # The AT-SPI application name is the program name: the same name as the
    # Mac fixture, so the suites look it up the same way.
    GLib.set_prgname(APP_NAME)
    GLib.set_application_name(APP_NAME)
    app = Fixture(opts)
    app.exit_code = None
    status = app.run([argv[0]])
    app.log.close()
    return app.exit_code if app.exit_code is not None else status


if __name__ == "__main__":
    sys.exit(main(sys.argv))
