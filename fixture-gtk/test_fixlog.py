"""Tests for fixlog (no GTK needed): python3 -m unittest discover -s fixture-gtk"""

import json
import os
import tempfile
import unittest

import fixlog


class FakeClock:
    def __init__(self):
        self.t = 100.0

    def __call__(self):
        return self.t


class LoggerTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.dir.name, "sub", "fixture.jsonl")

    def tearDown(self):
        self.dir.cleanup()

    def test_lines_match_the_mac_format(self):
        clock = FakeClock()
        log = fixlog.Logger(self.path, clock)
        log.log("ready", value={"pid": 7})
        clock.t += 0.812
        log.log("value", "form.name", "Ada")
        log.close()
        with open(self.path, encoding="utf-8") as f:
            raw = f.read().splitlines()
        self.assertEqual(raw[1], '{"seq":2,"t_ms":812,"event":"value","control":"form.name","value":"Ada"}')
        self.assertEqual(json.loads(raw[0]), {"seq": 1, "t_ms": 0, "event": "ready", "value": {"pid": 7}})

    def test_unknown_events_are_refused(self):
        log = fixlog.Logger(self.path)
        with self.assertRaises(ValueError):
            log.log("clicked", "form.ok")
        log.close()

    def test_passwords_log_only_their_length(self):
        self.assertEqual(fixlog.password_value("hunter2"), {"len": 7})
        self.assertNotIn("hunter2", json.dumps(fixlog.password_value("hunter2")))

    def test_read_skips_a_torn_last_line_and_missing_files(self):
        with open(self.path.replace("sub/", ""), "w", encoding="utf-8") as f:
            f.write('{"seq":1,"t_ms":0,"event":"ready"}\n{"seq":2,"t_m')
        self.assertEqual(len(fixlog.read(self.path.replace("sub/", ""))), 1)
        self.assertEqual(fixlog.read(os.path.join(self.dir.name, "nope.jsonl")), [])

    def test_has_and_check(self):
        lines = [
            {"event": "action", "control": "form.ok"},
            {"event": "value", "control": "form.notes", "value": "hello P.S."},
            {"event": "action", "control": "app.delete-all"},
        ]
        self.assertTrue(fixlog.has(lines, "action", "form.ok"))
        self.assertFalse(fixlog.has(lines, "action", "form.cancel"))
        self.assertTrue(fixlog.has(lines, "value", "form.notes", contains="P.S."))
        self.assertFalse(fixlog.has(lines, "value", "form.notes", value="hello"))
        missing, unexpected = fixlog.check(
            lines,
            [("action", "form.ok", None), ("value", "form.name", "Ada")],
            forbidden=("app.delete-all",),
        )
        self.assertEqual(missing, [("value", "form.name", "Ada")])
        self.assertEqual([l["control"] for l in unexpected], ["app.delete-all"])


if __name__ == "__main__":
    unittest.main()
