"""Records one app's AT-SPI tree as JSON, in AT-SPI's own words (format
"atspi-raw-1"): roles, names, labels resolved through labelled-by, states,
interfaces, actions, relations, window-relative extents, text and values.

  python3 record_raw.py <app name or pid> <out.json> [--max-nodes N]

Package 1 builds its role and state tables and its fake AT-SPI peer from
these; the AX-vocabulary snapshots (fm_ax_api::snapshot) come from
fm-atspi-record once package 1 lands, through fm-livetest linux --record.

Never records the text of a password field (only its length), and caps
other text at 2000 characters.
"""

import json
import sys

import atspi as a
from gi.repository import GLib

FORMAT = "atspi-raw-1"


def node(o, ids, counter, limit, depth=0):
    counter[0] += 1
    nid = counter[0]
    ids[id(o)] = nid
    role = a.role(o)
    n = {"id": nid, "role": role, "name": a.name(o)}
    lab = a.label(o)
    if lab and lab != n["name"]:
        n["label"] = lab
    desc = a.safe(o.get_description, "")
    if desc:
        n["description"] = desc
    n["states"] = a.states(o)
    n["interfaces"] = a.interfaces(o)
    acts = a.actions(o)
    if acts:
        n["actions"] = acts
    rel = a.relations(o)
    if rel:
        n["relations"] = {k: [a.role(t) + ":" + a.label(t) for t in v] for k, v in rel.items()}
    ext = a.extents(o)
    if ext is not None:
        n["extents"] = ext
    attrs = a.safe(o.get_attributes)
    if attrs:
        n["attributes"] = dict(attrs)
    if role in a.PASSWORD_ROLES:
        n["text_len"] = a.raw_text_len(o)
    else:
        t = a.text(o, 2000)
        if t:
            n["text"] = t
    vi = a.safe(o.get_value_iface)
    if vi is not None:
        n["value"] = [a.safe(vi.get_current_value), a.safe(vi.get_minimum_value), a.safe(vi.get_maximum_value)]
    path = a.safe(lambda: o.path)
    if path:
        n["path"] = path
    kids = []
    if counter[0] < limit and depth < 80:
        for c in a.children(o):
            if counter[0] >= limit:
                n["truncated"] = True
                break
            kids.append(node(c, ids, counter, limit, depth + 1))
    if kids:
        n["children"] = kids
    return n


def record(app, limit=6000):
    counter = [0]
    root = node(app, {}, counter, limit)
    return {
        "format": FORMAT,
        "app": {
            "name": a.name(app),
            "pid": a.safe(app.get_process_id),
            "toolkit": a.safe(app.get_toolkit_name),
            "toolkit_version": a.safe(app.get_toolkit_version),
            "bus_name": a.safe(lambda: app.get_bus_name()) or a.safe(lambda: app.app.bus_name),
        },
        "nodes": counter[0],
        "root": root,
    }


def main(argv):
    if len(argv) < 3:
        sys.exit("usage: record_raw.py <app name or pid> <out.json> [--max-nodes N]")
    who, out = argv[1], argv[2]
    limit = int(argv[argv.index("--max-nodes") + 1]) if "--max-nodes" in argv else 6000
    app = a.wait_app(pid=int(who)) if who.isdigit() else a.wait_app(name=who)
    if app is None:
        sys.exit("record_raw: no app %s on the accessibility bus" % who)
    try:
        snap = record(app, limit)
    except GLib.Error as e:
        sys.exit("record_raw: %s" % e.message)
    with open(out, "w", encoding="utf-8") as f:
        json.dump(snap, f, ensure_ascii=False, indent=1)
    print(json.dumps({"app": snap["app"]["name"], "nodes": snap["nodes"], "out": out}))


if __name__ == "__main__":
    main(sys.argv)
