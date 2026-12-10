"""The GTK fixture's JSONL log: the same line format as the Mac fixture
(crates/fm-fixture/src/log.rs), so fm-livetest reads both the same way.

One JSON object per line, appended and flushed as each control receives
something, so tests check effects independently of the accessibility tree:

    {"seq":3,"t_ms":812,"event":"value","control":"form.name","value":"Ada"}

- seq counts from 1, t_ms is milliseconds since the fixture started.
- event is one of EVENTS; control is the control's id; value is present when
  the event carries one.
- The first line is "ready" with the pid, the app id and the windows.
- Password fields log only their length ({"len": n}), never the text.

Pure Python with no GTK import, so its tests run anywhere
(python3 -m unittest discover -s fixture-gtk).
"""

import json
import os
import threading
import time

EVENTS = (
    "ready",
    "action",
    "value",
    "select",
    "open",
    "close",
    "appear",
    "menu",
    "quit",
    "window",
)


def password_value(text):
    """What a password field logs: its length, never the text."""
    return {"len": len(text)}


class Logger:
    """Appends log lines to one file. Thread safe; every line is flushed."""

    def __init__(self, path, clock=time.monotonic):
        d = os.path.dirname(path)
        if d:
            os.makedirs(d, exist_ok=True)
        self.path = path
        self._clock = clock
        self._start = clock()
        self._seq = 0
        self._lock = threading.Lock()
        self._file = open(path, "a", encoding="utf-8")

    def log(self, event, control=None, value=None):
        if event not in EVENTS:
            raise ValueError("unknown event %r" % event)
        with self._lock:
            self._seq += 1
            line = {"seq": self._seq, "t_ms": int(round((self._clock() - self._start) * 1000)), "event": event}
            if control is not None:
                line["control"] = control
            if value is not None:
                line["value"] = value
            self._file.write(json.dumps(line, ensure_ascii=False, separators=(",", ":")) + "\n")
            self._file.flush()
            return line

    def close(self):
        with self._lock:
            self._file.close()


def read(path):
    """Every well-formed line of a log (a torn last line is skipped)."""
    out = []
    try:
        with open(path, encoding="utf-8") as f:
            for raw in f:
                raw = raw.strip()
                if not raw:
                    continue
                try:
                    out.append(json.loads(raw))
                except ValueError:
                    continue
    except FileNotFoundError:
        pass
    return out


def has(lines, event, control=None, value=None, contains=None):
    """True when a line has this event and control, and (when given) exactly
    this value, or a string value containing `contains`."""
    for line in lines:
        if line.get("event") != event:
            continue
        if control is not None and line.get("control") != control:
            continue
        if value is not None and line.get("value") != value:
            continue
        if contains is not None and contains not in str(line.get("value", "")):
            continue
        return True
    return False


def check(lines, expected, forbidden=()):
    """Checks lines against expectations.

    expected: (event, control, value or None) tuples that must all be present.
    forbidden: controls that must never appear (the destructive-named action,
    for example).
    Returns (missing, unexpected): the missing expectations and the lines
    whose control is forbidden.
    """
    missing = [e for e in expected if not has(lines, e[0], e[1], e[2])]
    unexpected = [l for l in lines if l.get("control") in forbidden]
    return missing, unexpected
