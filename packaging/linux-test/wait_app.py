"""Waits until an app the harness started is on the accessibility bus with a
window, and prints {"app": name, "pid": pid, "toolkit": ...}.
  python3 wait_app.py <texteditor|files|settings|calculator|firefox|name> [timeout s]"""
import json
import sys

import atspi as a

# The names apps register under on the accessibility bus (their program
# names), tried in order.
NAMES = {
    "texteditor": ["gnome-text-editor", "Text Editor"],
    "files": ["nautilus", "org.gnome.Nautilus", "Files"],
    "settings": ["gnome-control-center", "Settings"],
    "calculator": ["gnome-calculator", "Calculator"],
    "firefox": ["Firefox", "firefox"],
}

key = sys.argv[1]
timeout = float(sys.argv[2]) if len(sys.argv) > 2 else 30


def look():
    for n in NAMES.get(key, [key]):
        app = a.app_by_name(n)
        if app is not None and a.safe(app.get_child_count, 0) > 0:
            return app
    return None


app = a.wait_for(look, timeout, 0.5)
if app is None:
    sys.exit("wait_app: %s is not on the accessibility bus after %.0f s; apps: %s" % (key, timeout, [a.name(x) for x in a.apps()]))
print(json.dumps({"app": a.name(app), "pid": a.safe(app.get_process_id), "toolkit": "%s %s" % (a.safe(app.get_toolkit_name), a.safe(app.get_toolkit_version))}))
