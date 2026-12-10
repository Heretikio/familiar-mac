"""AT-SPI helpers for the live harness on the test machine (python3-gobject and the Atspi
typelib, both part of Fedora Workstation). Run with the test session's
environment (env.sh, or fm-livetest linux, which sets it).

Carried over from the M0 spike helper (LINUX-SPIKES spike 2) with its two
rules:
- libatspi caches states and refreshes them from events, which a script
  without a main loop never processes, so states() drops the cached entry
  first (clear_cache_single).
- set_cache_mask(Cache.NONE) on the desktop made every later call hang, so
  it is never used.
"""

import json
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402

Atspi.init()
Atspi.set_timeout(3000, 8000)

PASSWORD_ROLES = ("password text",)


def desktop():
    return Atspi.get_desktop(0)


def children(o, limit=400):
    out = []
    try:
        n = o.get_child_count()
    except GLib.Error:
        return out
    for i in range(min(n, limit)):
        try:
            c = o.get_child_at_index(i)
        except GLib.Error:
            continue
        if c is not None:
            out.append(c)
    return out


def apps():
    return children(desktop())


def safe(f, default=None):
    try:
        return f()
    except (GLib.Error, AttributeError, TypeError):
        return default


def app_by_pid(pid):
    for a in apps():
        if safe(a.get_process_id) == pid:
            return a
    return None


def app_by_name(name):
    low = name.lower()
    for a in apps():
        if (safe(a.get_name, "") or "").lower() == low:
            return a
    for a in apps():
        if low in (safe(a.get_name, "") or "").lower():
            return a
    return None


def wait_for(fn, timeout=15.0, step=0.3):
    end = time.time() + timeout
    while True:
        v = fn()
        if v or time.time() >= end:
            return v
        time.sleep(step)


def wait_app(pid=None, name=None, timeout=15.0):
    """The app, once it is on the bus with at least one window."""

    def look():
        a = app_by_pid(pid) if pid is not None else app_by_name(name)
        return a if a is not None and safe(a.get_child_count, 0) > 0 else None

    return wait_for(look, timeout)


def role(o):
    return safe(o.get_role_name, "?")


def name(o):
    return safe(o.get_name, "") or ""


def states(o):
    try:
        try:
            o.clear_cache_single()
        except Exception:
            pass
        return [s.value_nick for s in o.get_state_set().get_states()]
    except GLib.Error:
        return []


def interfaces(o):
    return list(safe(o.get_interfaces, []) or [])


def actions(o):
    ai = safe(o.get_action_iface)
    if ai is None:
        return []
    return [safe(lambda i=i: ai.get_action_name(i), "") for i in range(safe(ai.get_n_actions, 0))]


def do(o, action):
    ai = o.get_action_iface()
    for i in range(ai.get_n_actions()):
        if ai.get_action_name(i) == action:
            return ai.do_action(i)
    raise RuntimeError("no action %s on %s %r (have %s)" % (action, role(o), label(o), actions(o)))


def text(o, limit=2000):
    """The text of a Text object; never the text of a password field."""
    if role(o) in PASSWORD_ROLES:
        return None
    ti = safe(o.get_text_iface)
    if ti is None:
        return None
    try:
        n = ti.get_character_count()
        return Atspi.Text.get_text(ti, 0, min(n, limit) if limit else n)
    except GLib.Error:
        return None


def raw_text_len(o):
    """Character count of a Text object (used to check a password field
    without reading it)."""
    ti = safe(o.get_text_iface)
    return safe(ti.get_character_count) if ti is not None else None


def relations(o):
    out = {}
    for rel in safe(o.get_relation_set, []) or []:
        t = safe(lambda: rel.get_relation_type().value_nick, "?")
        out.setdefault(t, [])
        for i in range(safe(rel.get_n_targets, 0)):
            tgt = safe(lambda i=i: rel.get_target(i))
            if tgt is not None:
                out[t].append(tgt)
    return out


def label(o):
    """Name, or (GTK4 menu items have an empty name) the name or text of the
    labelled-by target (LINUX-SPIKES finding 2)."""
    n = name(o)
    if n:
        return n
    for tgt in relations(o).get("labelled-by", []):
        n = name(tgt) or (text(tgt, 200) or "")
        if n:
            return n
    return ""


def extents(o):
    ci = safe(o.get_component_iface)
    if ci is None:
        return None
    r = safe(lambda: ci.get_extents(Atspi.CoordType.WINDOW))
    return [r.x, r.y, r.width, r.height] if r is not None else None


def walk(o, depth=0, maxdepth=60, counter=None, limit=6000):
    if counter is None:
        counter = [0]
    counter[0] += 1
    yield depth, o
    if depth >= maxdepth or counter[0] > limit:
        return
    for c in children(o):
        yield from walk(c, depth + 1, maxdepth, counter, limit)


def find(root, role_is=None, label_is=None, label_has=None, showing=None):
    out = []
    for _d, x in walk(root):
        if role_is is not None and role(x) != role_is:
            continue
        lb = label(x)
        if label_is is not None and lb != label_is:
            continue
        if label_has is not None and label_has.lower() not in lb.lower():
            continue
        if showing is not None and (("showing" in states(x)) != showing):
            continue
        out.append(x)
    return out


def find1(root, **kw):
    r = find(root, **kw)
    return r[0] if r else None


def windows(app):
    """Top-level windows: the direct children of the application, whatever
    their role (GTK 4.22 windows are `filler`; LINUX-SPIKES finding 1)."""
    return children(app)


def window_named(app, title):
    for w in windows(app):
        if name(w) == title:
            return w
    return None


# ---- results ---------------------------------------------------------------
#
# Drivers print one JSON object per result on stdout; fm-livetest linux turns
# them into report lines: {"test": "...", "result": "pass|fail|skip",
# "detail": "..."}. Anything else on stdout is ignored.


def result(test, ok, detail=""):
    word = ok if isinstance(ok, str) else ("pass" if ok else "fail")
    print(json.dumps({"test": test, "result": word, "detail": str(detail)[:600]}), flush=True)
    return word == "pass"


def attempt(test, fn):
    """fn returns (ok, detail); an exception is a failure with its message."""
    try:
        ok, detail = fn()
    except Exception as e:  # noqa: BLE001 (a driver reports every error)
        return result(test, False, "%s: %s" % (type(e).__name__, e))
    return result(test, ok, detail)


def note(*parts):
    print(*parts, file=sys.stderr, flush=True)
