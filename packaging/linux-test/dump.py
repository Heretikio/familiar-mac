"""Prints an app's AT-SPI tree, one object per line (role, label, actions,
text, states). For a person reading a tree on the test machine; the harness records
trees with record_raw.py.
  python3 dump.py <app name or pid> [max depth]"""
import sys

import atspi as a

who = sys.argv[1]
app = a.wait_app(pid=int(who)) if who.isdigit() else a.wait_app(name=who)
if app is None:
    sys.exit("no app " + who)
md = int(sys.argv[2]) if len(sys.argv) > 2 else 60
n = 0
for d, x in a.walk(app, 0, md):
    n += 1
    bits = [a.role(x), repr(a.label(x))]
    acts = a.actions(x)
    if acts:
        bits.append("act=" + ",".join(acts))
    t = a.text(x, 60)
    if t:
        bits.append("text=" + repr(t))
    st = [s for s in a.states(x) if s in ("focused", "active", "selected", "checked", "expanded", "editable", "sensitive", "showing")]
    print("  " * min(d, 30) + " ".join(bits) + " [" + ",".join(st) + "]")
print("# nodes:", n)
