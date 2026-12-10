"""The focus test (LINUX-SPIKES spike 6, open item; provisional decision 9:
no --unsafe-mode): where does the keyboard go after background actions?

Holds one Mutter RemoteDesktop session for its whole run (a headless seat
has no keyboard until one exists; spike 7 edge 3), starts a standalone Text
Editor on a scratch note (it opens on top and takes the keyboard; spike 6),
then performs each background action on the GTK fixture (already running in
the session) and types one marker letter after it. The letter landing in
Text Editor means the keyboard stayed; anything else means it moved. AT-SPI
focus and activation events seen during each step are reported too.

  python3 focus_test.py --scratch <folder>

Prints one JSON result per line (atspi.result): pass when the keyboard
stayed, skip (a finding, not a failure) when it moved, fail only when the
test itself could not run.
"""

import argparse
import os
import subprocess
import time

import atspi as a
from gi.repository import Atspi, Gio, GLib

RD, RDP = "org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop"
FIXTURE_ID, FIXTURE_PATH = "io.heretik.FamiliarFixture", "/io/heretik/FamiliarFixture"
SHIFT = 0xFFE1

bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
events = []


def call(dest, path, iface, method, args=None):
    return bus.call_sync(dest, path, iface, method, args, None, Gio.DBusCallFlags.NONE, 10000, None)


def pump(sec):
    ctx = GLib.MainContext.default()
    end = time.time() + sec
    while time.time() < end:
        while ctx.iteration(False):
            pass
        time.sleep(0.02)


def on_event(ev):
    try:
        who = ev.source.get_application().get_name()
    except Exception:  # noqa: BLE001 (events from vanished objects)
        who = "?"
    if ev.type.startswith("window:activate") or ev.type.startswith("window:deactivate") or (ev.type.startswith("object:state-changed:focused") and ev.detail1 == 1) or (ev.type.startswith("object:state-changed:active") and ev.detail1 == 1):
        events.append("%s %s %s" % (who, ev.type.replace("object:state-changed:", ""), a.role(ev.source)))


class Keyboard:
    """One RemoteDesktop session, held open."""

    def __init__(self):
        self.session = call(RD, RDP, RD, "CreateSession").unpack()[0]
        call(RD, self.session, RD + ".Session", "Start")
        pump(1.0)
        # The first keysym of a session is lost (spike 7 edge 1): prime it.
        self.tap(SHIFT)

    def key(self, sym, down):
        call(RD, self.session, RD + ".Session", "NotifyKeyboardKeysym", GLib.Variant("(ub)", (sym, down)))

    def tap(self, sym):
        self.key(sym, True)
        pump(0.03)
        self.key(sym, False)
        pump(0.05)

    def type(self, ch):
        self.tap(ord(ch))

    def stop(self):
        try:
            call(RD, self.session, RD + ".Session", "Stop")
        except GLib.Error:
            pass


def te_text(te):
    views = [x for x in a.find(te, role_is="text") if "editable" in a.states(x)]
    return "".join(a.text(v) or "" for v in views)


def fixture_lines(log):
    try:
        with open(log, encoding="utf-8") as f:
            return len(f.readlines())
    except OSError:
        return 0


def gtk_activate(name, param=None):
    args = [param] if param is not None else []
    call(FIXTURE_ID, FIXTURE_PATH, "org.gtk.Actions", "Activate", GLib.Variant("(sava{sv})", (name, args, {})))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--scratch", required=True)
    o = p.parse_args()
    fx = a.app_by_name("Familiar Fixture")
    if fx is None:
        return a.result("focus: the fixture is running", False, "Familiar Fixture is not on the bus")
    form = a.window_named(fx, "Fixture Form")
    lst = a.window_named(fx, "Fixture List")
    note = os.path.join(o.scratch, "focus-note.txt")
    with open(note, "w", encoding="utf-8") as f:
        f.write("")
    here = os.path.dirname(os.path.abspath(__file__))
    kb = None
    lst_ev = Atspi.EventListener.new(on_event)
    for t in ("window:activate", "window:deactivate", "object:state-changed:focused", "object:state-changed:active"):
        lst_ev.register(t)
    try:
        subprocess.run([os.path.join(here, "launch.sh"), "focus-texteditor", "gnome-text-editor", "--standalone", note], check=True, timeout=20)
        te = a.wait_for(lambda: next((x for x in a.apps() if a.name(x) == "gnome-text-editor" and any("focus-note" in a.name(w) for w in a.windows(x))), None), 20, 0.5)
        if te is None:
            return a.result("focus: Text Editor opens on top", False, "Text Editor did not appear")
        # The shell may be in its overview (it returns there when the last
        # window closes); typed keys then go to its search.
        call("org.gnome.Shell", "/org/gnome/Shell", "org.freedesktop.DBus.Properties", "Set",
             GLib.Variant("(ssv)", ("org.gnome.Shell", "OverviewActive", GLib.Variant("b", False))))
        pump(2.0)
        # The keyboard session starts after Text Editor is mapped: a key
        # press just before a window maps makes the shell refuse it focus
        # (focus-stealing prevention compares the two times).
        kb = Keyboard()
        kb.type("a")
        pump(0.6)
        start = te_text(te)
        if not a.result("focus: keys reach the newest window (Text Editor)", start.endswith("a"), "Text Editor text %r; fixture Name %r; active windows %s" % (start, a.text(a.find1(form, role_is="text", label_is="Name")), active_windows())):
            return
        steps = [
            ("press a button (OK)", lambda: a.do(a.find1(form, role_is="button", label_is="OK"), "click")),
            ("set text (Name)", lambda: a.find1(form, role_is="text", label_is="Name").get_editable_text_iface().set_text_contents("focus")),
            ("toggle a switch (Notify)", lambda: a.do(a.find1(form, role_is="switch", label_is="Notify"), "toggle")),
            ("select a list row (Selection)", lambda: a.find1(lst, role_is="list").get_selection_iface().select_child(3)),
            ("row action (row.open)", lambda: a.do(a.find1(lst, role_is="list item", label_is="Apples"), "row.open")),
            ("window GTK action (win.reset-form)", lambda: a.do(form, "win.reset-form")),
            ("org.gtk.Actions (hello)", lambda: gtk_activate("hello")),
            ("popover open and close (Actions menu)", lambda: popover(form)),
            ("a dialog opened by an app action", lambda: gtk_activate("open-dialog")),
        ]
        letters = "bcdefghijk"
        for (label, act), ch in zip(steps, letters):
            events.clear()
            before_te = te_text(te)
            try:
                act()
            except Exception as e:  # noqa: BLE001
                a.result("focus: after %s" % label, False, "the action failed: %s" % e)
                continue
            pump(1.0)
            kb.type(ch)
            pump(0.7)
            after_te = te_text(te)
            stayed = after_te.endswith(ch) and len(after_te) == len(before_te) + 1
            seen = sorted(set(events))[:6]
            if stayed:
                a.result("focus: after %s" % label, True, "keys stayed in Text Editor; focus events %s" % seen)
            else:
                name = a.text(a.find1(form, role_is="text", label_is="Name")) or ""
                where = "the fixture's Name field" if name.endswith(ch) else "no window Familiar can read"
                a.result("focus: after %s" % label, "skip", "keyboard moved: %r landed in %s; focus events %s" % (ch, where, seen))
                # A standalone Text Editor owns no bus name and cannot be
                # re-activated without a pointer click, so later steps read
                # from wherever the keyboard went; the order puts the
                # expected-clean routes first.
                gtk_close_dialog(fx)
                pump(1.0)
        gtk_close_dialog(fx)
    finally:
        if kb is not None:
            kb.stop()
        subprocess.run(["systemctl", "--user", "stop", "fam-app-focus-texteditor"], timeout=20, env=dict(os.environ, DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/%d/bus" % os.getuid()))


def popover(form):
    """Opens the Actions menu popover and closes it again (the same button,
    found once: while the popover is open the tree under it changes)."""
    mb = a.find1(form, role_is="toggle button", label_is="Actions")
    a.do(mb, "click")
    pump(0.8)
    a.do(mb, "click")


def active_windows():
    out = []
    for app in a.apps():
        for w in a.windows(app):
            if "active" in a.states(w):
                out.append("%s: %s" % (a.name(app), a.name(w)))
    return out


def gtk_close_dialog(fx):
    d = a.window_named(fx, "Fixture Dialog")
    if d is not None:
        b = a.find1(d, role_is="button", label_is="Cancel")
        if b is not None:
            a.do(b, "click")


if __name__ == "__main__":
    main()
