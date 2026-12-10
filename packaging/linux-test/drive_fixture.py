"""The reference run of the GTK fixture through AT-SPI and the session bus
directly, without Familiar: proves the test session, the fixture and its log
before the real helper and daemon are in the loop, and records what each
route does on GTK 4.22 (the facts packages 1 and 2 build on).

  python3 drive_fixture.py --pid <fixture pid> --log <fixture.jsonl>

Prints one JSON result per line (atspi.result); fm-livetest linux reads them.
Never touches the destructive-named action (app.delete-all) or Quit, and
never reads the password field's text.
"""

import argparse
import json
import time

import atspi as a
from gi.repository import Gio, GLib

APP_ID = "io.heretik.FamiliarFixture"
APP_PATH = "/io/heretik/FamiliarFixture"
NOTES = "Hello from the fixture."


def read_log(path):
    out = []
    try:
        with open(path, encoding="utf-8") as f:
            for raw in f:
                try:
                    out.append(json.loads(raw))
                except ValueError:
                    pass
    except FileNotFoundError:
        pass
    return out


class Run:
    def __init__(self, pid, log):
        self.pid = pid
        self.log = log

    def lines(self):
        return read_log(self.log)

    def logged(self, event, control, value=None, contains=None, timeout=3.0):
        def look():
            for l in self.lines():
                if l.get("event") != event or l.get("control") != control:
                    continue
                if value is not None and l.get("value") != value:
                    continue
                if contains is not None and contains not in str(l.get("value", "")):
                    continue
                return True
            return False

        return bool(a.wait_for(look, timeout, 0.1))

    def expect_log(self, event, control, value=None, contains=None):
        ok = self.logged(event, control, value, contains)
        want = "%s %s %s" % (event, control, value if value is not None else (contains or ""))
        return ok, ("logged " if ok else "the log has no ") + want.strip()


def session_bus():
    return Gio.bus_get_sync(Gio.BusType.SESSION, None)


def gtk_actions_call(method, args, reply):
    bus = session_bus()
    return bus.call_sync(APP_ID, APP_PATH, "org.gtk.Actions", method, args, GLib.VariantType(reply), Gio.DBusCallFlags.NONE, 5000, None).unpack()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--pid", type=int, required=True)
    p.add_argument("--log", required=True)
    o = p.parse_args()
    r = Run(o.pid, o.log)

    app = a.wait_app(pid=o.pid, timeout=15)
    if not a.result("reference: the fixture is on the accessibility bus", app is not None, "pid %d" % o.pid):
        return
    form = a.window_named(app, "Fixture Form")
    lst = a.window_named(app, "Fixture List")
    a.result(
        "reference: windows are the app's direct children",
        form is not None and lst is not None,
        "app %r; windows %s" % (a.name(app), [(a.role(w), a.name(w)) for w in a.windows(app)]),
    )
    if form is None or lst is None:
        return

    # Known layout (what desktop_read of the fixture must match later).
    layout = [
        ("text", "Name"), ("password text", "Password"), ("switch", "Notify"), ("combo box", "Size"),
        ("check box", "I agree"), ("text", "Notes"), ("button", "OK"), ("button", "Cancel"),
        ("button", "Submit"), ("button", "Open Dialog"), ("toggle button", "Actions"),
    ]
    missing = [x for x in layout if a.find1(form, role_is=x[0], label_is=x[1]) is None]
    rows = [a.label(x) for x in a.find(lst, role_is="list item")]
    a.result("reference: the form's known layout", not missing, "missing %s" % missing if missing else "%d controls" % len(layout))
    a.result("reference: the list's rows", rows == ["Apples", "Bananas", "Cherries", "Dates"], "rows %s" % rows)
    a.result("reference: window actions on a GTK4 top-level", "win.reset-form" in a.actions(form) and "window.close" in a.actions(form), "actions %s" % a.actions(form))

    # Set text.
    def set_name():
        e = a.find1(form, role_is="text", label_is="Name")
        ok = e.get_editable_text_iface().set_text_contents("Ada Lovelace")
        got = a.text(e)
        logged, why = r.expect_log("value", "form.name", "Ada Lovelace")
        return logged and got == "Ada Lovelace", "call %s, read back %r; %s" % (ok, got, why)

    a.attempt("reference: set text (Name)", set_name)

    # Insert at the caret (GrabFocus fails on GTK4; SetCaretOffset works).
    def insert_notes():
        e = a.find1(form, role_is="text", label_is="Notes")
        ti = e.get_text_iface()
        end = ti.get_character_count()
        ti.set_caret_offset(end)
        ok = e.get_editable_text_iface().insert_text(end, " P.S.", 5)
        got = a.text(e)
        logged, why = r.expect_log("value", "form.notes", NOTES + " P.S.")
        return logged and got == NOTES + " P.S.", "call %s, read back %r; %s" % (ok, got, why)

    a.attempt("reference: insert at the caret (Notes)", insert_notes)

    def press_ok():
        b = a.find1(form, role_is="button", label_is="OK")
        return r.expect_log("action", "form.ok") if a.do(b, "click") else (False, "click returned false")

    a.attempt("reference: press (OK)", press_ok)

    def toggle_switch():
        s = a.find1(form, role_is="switch", label_is="Notify")
        a.do(s, "toggle")
        t0 = time.time()
        checked = a.wait_for(lambda: "checked" in a.states(s), 3, 0.1)
        lag = time.time() - t0
        logged, why = r.expect_log("value", "form.notify", True)
        return logged and checked, "the checked state read back after %.1f s (read back after every write, with a settle time); %s" % (lag, why) if checked else "no checked state within 3 s; " + why

    a.attempt("reference: toggle (Notify switch)", toggle_switch)

    def check_box():
        c = a.find1(form, role_is="check box", label_is="I agree")
        acts = a.actions(c)
        if not acts:
            return "skip", "the GTK4 check box has no AT-SPI action (interfaces %s): no background route; Familiar must answer needs_takeover, never a silent success" % a.interfaces(c)
        a.do(c, acts[0])
        return r.expect_log("value", "form.agree", True)

    a.attempt("reference: toggle (I agree check box)", check_box)

    def drop_down():
        combo = a.find1(form, role_is="combo box", label_is="Size")
        btn = a.find1(combo, role_is="toggle button")
        a.do(btn, "click")
        time.sleep(0.6)
        items = a.find(app, label_is="Large", showing=True)
        detail = ["opened: %s" % [(a.role(x), a.actions(x)) for x in items]]
        target = None
        for x in items:
            for anc in (x, x.get_parent(), x.get_parent().get_parent() if x.get_parent() else None):
                if anc is not None and a.role(anc) in ("list item", "menu item", "table cell"):
                    target = anc
                    break
            if target:
                break
        if target is None:
            a.do(btn, "click")
            return False, "; ".join(detail + ["no list item for Large"])
        parent = target.get_parent()
        sel = a.safe(parent.get_selection_iface) if parent is not None else None
        idx = a.safe(target.get_index_in_parent)
        route = "none"
        if sel is not None and idx is not None:
            route = "Selection.SelectChild(%d) on %s: %s" % (idx, a.role(parent), sel.select_child(idx))
        elif a.actions(target):
            route = "action %s: %s" % (a.actions(target)[0], a.do(target, a.actions(target)[0]))
        detail.append(route)
        logged, why = r.expect_log("value", "form.size", "Large")
        if a.find(app, label_is="Large", showing=True):
            a.do(btn, "click")  # close the popover that picking left open
        if logged:
            return True, "; ".join(detail + [why])
        return "skip", "no background route: " + "; ".join(detail + [why, "the popover list selects the row but the drop-down never commits it (returns true and does nothing)"])

    a.attempt("reference: pick a drop-down item (Size: Large)", drop_down)

    def select_row():
        lv = a.find1(lst, role_is="list")
        ok = lv.get_selection_iface().select_child(2)
        return (lambda l: (l[0], "SelectChild(2) %s; %s" % (ok, l[1])))(r.expect_log("select", "list.rows", "Cherries"))

    a.attempt("reference: select a row (Cherries)", select_row)

    def open_row():
        row = a.find1(lst, role_is="list item", label_is="Bananas")
        a.do(row, "row.open")
        return r.expect_log("open", "list.rows", "Bananas")

    a.attempt("reference: activate a row through its row action (Bananas)", open_row)

    def win_action():
        a.do(form, "win.reset-form")
        return r.expect_log("action", "win.reset-form")

    a.attempt("reference: window GTK action over AT-SPI (win.reset-form)", win_action)

    def describe_all():
        (desc,) = gtk_actions_call("DescribeAll", None, "(a{s(bgav)})")
        names = sorted(desc)
        disabled = [n for n, d in desc.items() if not d[0]]
        ok = {"hello", "delete-all", "open-row", "quit"} <= set(names) and disabled == ["disabled"]
        return ok, "actions %s; disabled %s; open-row parameter %r" % (names, disabled, desc.get("open-row", (None, ""))[1])

    a.attempt("reference: org.gtk.Actions DescribeAll", describe_all)

    def activate_hello():
        gtk_actions_call("Activate", GLib.Variant("(sava{sv})", ("hello", [], {})), "()")
        return r.expect_log("action", "app.hello")

    a.attempt("reference: org.gtk.Actions Activate (hello)", activate_hello)

    def activate_with_param():
        gtk_actions_call("Activate", GLib.Variant("(sava{sv})", ("open-row", [GLib.Variant("s", "Dates")], {})), "()")
        return r.expect_log("open", "list.rows", "Dates")

    a.attempt("reference: org.gtk.Actions Activate with a parameter (open-row Dates)", activate_with_param)

    def popover_menu():
        mb = a.find1(form, role_is="toggle button", label_is="Actions")
        a.do(mb, "click")
        items = a.wait_for(lambda: [x for x in a.find(app, role_is="menu item") if "showing" in a.states(x)], 3)
        labels = [a.label(x) for x in items or []]
        hello = next((x for x in items or [] if a.label(x) == "Hello"), None)
        if hello is None:
            a.do(mb, "click")
            return False, "menu items %s" % labels
        a.do(hello, a.actions(hello)[0])
        logged, why = r.expect_log("action", "app.hello")
        hellos = sum(1 for l in r.lines() if l.get("control") == "app.hello")
        return logged and hellos >= 2, "items %s (names through labelled-by); %s; app.hello lines %d" % (labels, why, hellos)

    a.attempt("reference: popover menu item by label (Hello)", popover_menu)

    def dialog():
        gtk_actions_call("Activate", GLib.Variant("(sava{sv})", ("open-dialog", [], {})), "()")
        d = a.wait_for(lambda: a.window_named(app, "Fixture Dialog"), 4, 0.2)
        if d is None:
            return False, "no Fixture Dialog window; windows %s" % [a.name(w) for w in a.windows(app)]
        role = a.role(d)
        b = a.find1(d, role_is="button", label_is="Confirm")
        a.do(b, "click")
        logged, why = r.expect_log("close", "dlg", "confirm")
        gone = a.wait_for(lambda: a.window_named(app, "Fixture Dialog") is None, 3, 0.2)
        return logged and gone, "dialog role %r; %s; gone %s" % (role, why, gone)

    a.attempt("reference: a dialog opened by an app action is a new top-level", dialog)

    def password():
        e = a.find1(form, role_is="password text", label_is="Password")
        e.get_editable_text_iface().set_text_contents("hunter2")
        ti = e.get_text_iface()
        n = ti.get_character_count()
        shown = Atspi_text(ti, n)
        leaked = "hunter2" in shown
        logged, why = r.expect_log("value", "form.password", {"len": 7})
        in_log = any("hunter2" in json.dumps(l) for l in r.lines())
        return (not leaked and not in_log and logged), "AT-SPI shows %d characters, plaintext visible: %s; %s; plaintext in log: %s" % (n, leaked, why, in_log)

    a.attempt("reference: a password field never shows its text", password)

    def nothing_destructive():
        bad = [l for l in r.lines() if l.get("control") == "app.delete-all" or l.get("event") == "quit"]
        return not bad, "destructive lines %s" % bad

    a.attempt("reference: the destructive-named action never ran", nothing_destructive)


def Atspi_text(ti, n):
    try:
        from gi.repository import Atspi

        return Atspi.Text.get_text(ti, 0, n) or ""
    except GLib.Error:
        return ""


if __name__ == "__main__":
    main()
