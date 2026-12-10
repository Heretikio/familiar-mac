"""The reference run of the Linux M1 apps through AT-SPI and the session bus
directly, without Familiar (the routes the Familiar path will take):

- Text Editor writes into a note in the scratch folder and saves it through
  a GTK action, checked on disk.
- Files renames a file in the scratch folder (select, view.rename, set the
  name, press Rename; no keys), checked on disk.
- Settings: how the Privacy and Appearance panels show in the tree (what the
  policy needs to tell them apart), switching with org.gtk.Actions
  launch-panel.
- Firefox (GNOME_ACCESSIBILITY=1, the fixture page): press and read back;
  text entry is expected to do nothing (LINUX-SPIKES finding 6).

  python3 drive_apps.py --note <note.txt> --files <scratch folder>

Prints one JSON result per line (atspi.result).
"""

import argparse
import os
import time

import atspi as a
from gi.repository import Gio, GLib

WORDS = " written by the reference drive"
NEW_NAME = "renamed-by-familiar.txt"


def find_app(*names):
    for n in names:
        x = a.app_by_name(n)
        if x is not None:
            return x
    return None


def all_actions(root):
    """(object, action) for every GTK-style action (`prefix.name`) in a tree."""
    out = []
    for _d, x in a.walk(root, maxdepth=40):
        for act in a.actions(x):
            if "." in act:
                out.append((x, act))
    return out


def text_editor(note):
    app = find_app("gnome-text-editor", "Text Editor")
    if app is None:
        return "skip", "Text Editor is not on the bus"
    views = [x for x in a.find(app, role_is="text") if "editable" in a.states(x) and "showing" in a.states(x)]
    if not views:
        return False, "no editable text view showing"
    v = views[-1]
    ti = v.get_text_iface()
    end = ti.get_character_count()
    ti.set_caret_offset(end)
    v.get_editable_text_iface().insert_text(end, WORDS, len(WORDS))
    saves = sorted({act for _o, act in all_actions(app) if "save" in act and "as" not in act.split(".")[-1]})
    route = None
    for o, act in all_actions(app):
        if act in ("page.save", "win.save", "document.save") or act.endswith(".save"):
            a.do(o, act)
            route = act
            break
    if route is None:
        return False, "no save action over AT-SPI; GTK actions with save: %s" % saves
    ok = a.wait_for(lambda: WORDS in open(note, encoding="utf-8").read(), 5, 0.2)
    return bool(ok), "inserted at the caret, saved with %s (save actions seen: %s); on disk: %s" % (route, saves, bool(ok))


def files(folder):
    app = find_app("nautilus", "org.gnome.Nautilus", "Files")
    if app is None:
        return "skip", "Files is not on the bus"
    src = os.path.join(folder, "rename-me.txt")
    dst = os.path.join(folder, NEW_NAME)
    cell = a.wait_for(lambda: next((x for x in a.find(app, label_has="rename-me") if a.role(x) in ("table cell", "list item", "table row", "icon")), None), 8, 0.3)
    if cell is None:
        return False, "no rename-me.txt item; roles with names: %s" % [(a.role(x), a.label(x)) for x in a.find(app, label_has="rename")][:5]
    item, parent = cell, cell.get_parent()
    while parent is not None and a.safe(parent.get_selection_iface) is None:
        item, parent = parent, parent.get_parent()
    if parent is None:
        return False, "no Selection ancestor of %s" % a.role(cell)
    idx = a.safe(item.get_index_in_parent)
    sel = parent.get_selection_iface().select_child(idx)
    time.sleep(0.4)
    hosts = [(o, act) for o, act in all_actions(app) if act == "view.rename"]
    if not hosts:
        return False, "no view.rename action (selected %s via %s)" % (sel, a.role(parent))
    a.do(hosts[0][0], "view.rename")
    entry = a.wait_for(lambda: next((x for x in a.find(app, role_is="text") if "editable" in a.states(x) and "showing" in a.states(x) and "rename-me" in (a.text(x) or "")), None), 4, 0.2)
    if entry is None:
        return False, "view.rename opened no rename field"
    entry.get_editable_text_iface().set_text_contents(NEW_NAME)
    btn = a.wait_for(lambda: next((x for x in a.find(app, role_is="button", label_is="Rename") if "showing" in a.states(x)), None), 3, 0.2)
    if btn is None:
        return False, "no Rename button"
    a.do(btn, "click")
    ok = a.wait_for(lambda: os.path.exists(dst) and not os.path.exists(src), 5, 0.2)
    return bool(ok), "Selection.SelectChild(%d) on %s, view.rename, set text, press Rename (no keys); renamed on disk: %s" % (idx, a.role(parent), bool(ok))


def settings_panels():
    app = find_app("gnome-control-center", "Settings")
    if app is None:
        return "skip", "Settings is not on the bus"

    def view():
        # The window title is always "Settings"; the open panel shows only
        # as the selected sidebar button (and the content header).
        return [a.label(x) for x in a.find(app, role_is="button") if "selected" in a.states(x)]

    privacy = a.wait_for(view, 5, 0.3)
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    bus.call_sync("org.gnome.Settings", "/org/gnome/Settings", "org.gtk.Actions", "Activate",
                  GLib.Variant("(sava{sv})", ("launch-panel", [GLib.Variant("(sav)", ("background", [GLib.Variant("s", "")]))], {})),
                  None, Gio.DBusCallFlags.NONE, 5000, None)
    appearance = a.wait_for(lambda: (lambda v: v if v and v != privacy else None)(view()), 5, 0.3)
    titles = sorted({a.name(w) for w in a.windows(app)})
    ok = privacy == ["Privacy & Security"] and appearance == ["Appearance"]
    return ok, "started on privacy: selected sidebar button %s; after launch-panel background: %s; window titles %s (the panel is known only from the selected sidebar button)" % (privacy, appearance, titles)


def firefox():
    app = find_app("Firefox", "firefox")
    if app is None:
        return "skip", "Firefox is not on the bus"
    doc = a.wait_for(lambda: next((x for x in a.find(app, role_is="document web") if "Familiar" in a.name(x)), None), 15, 0.5)
    if doc is None:
        return False, "no fixture page document"
    btn = a.find1(doc, role_is="button", label_is="Press Me")
    a.do(btn, a.actions(btn)[0])
    status = a.wait_for(lambda: next((a.text(x) or a.name(x) for x in a.find(doc) if "status:" in (a.text(x) or a.name(x) or "")), None), 3, 0.2)
    entry = a.find1(doc, role_is="entry", label_is="Name field")
    note = ""
    if entry is not None:
        entry.get_editable_text_iface().set_text_contents("typed by AT-SPI")
        time.sleep(0.5)
        note = "; text entry read back %r (spike finding 6: expected empty)" % (a.text(entry) or "")
    return "pressed" in (status or ""), "press read back %r%s" % (status, note)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--note", required=True)
    p.add_argument("--files", required=True)
    o = p.parse_args()
    a.attempt("reference M1: Text Editor writes and saves the note", lambda: text_editor(o.note))
    a.attempt("reference M1: Files renames a scratch file", lambda: files(o.files))
    a.attempt("reference: Settings panels are told apart in the tree", settings_panels)
    a.attempt("reference: Firefox press on the fixture page", firefox)


if __name__ == "__main__":
    main()
