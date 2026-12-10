//! Every Linux snapshot under `tests/snapshots/` (recorded with
//! `fm-atspi-record` in package 5's test session on the test machine, plus the
//! synthetic fixture recording) loads into FakeAx and keeps the rules the
//! backend promises: only AX role and subrole words the engine knows, the
//! application's children are all windows (GTK4 `filler` top-levels
//! included), and no password field carries a value or a selection.

use std::path::PathBuf;

use fm_ax_api::AxBackend;
use fm_ax_api::fake::FakeAx;
use fm_ax_api::names::{role, subrole};
use fm_ax_api::snapshot::{SnapNode, Snapshot};

fn snapshots() -> Vec<(PathBuf, Snapshot)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            let snap =
                Snapshot::from_json(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            (p, snap)
        })
        .collect()
}

fn walk<'a>(n: &'a SnapNode, out: &mut Vec<&'a SnapNode>) {
    out.push(n);
    for c in &n.children {
        walk(c, out);
    }
}

#[test]
fn there_is_at_least_the_synthetic_fixture() {
    assert!(
        snapshots()
            .iter()
            .any(|(p, _)| p.ends_with("synthetic-gtk-fixture.json"))
    );
}

#[test]
fn every_snapshot_loads_into_fake_ax() {
    for (p, snap) in snapshots() {
        let fake =
            FakeAx::from_snapshot(snap.clone()).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let root = fake.app_element(snap.app.pid);
        assert!(fake.attr(&root, "AXRole").is_ok(), "{}", p.display());
    }
}

#[test]
fn roles_are_engine_words_and_top_levels_are_windows() {
    for (p, snap) in snapshots() {
        let name = p.display();
        assert_eq!(snap.root.role, role::AXApplication, "{name}");
        for w in &snap.root.children {
            assert_eq!(w.role, role::AXWindow, "{name}: top-level {}", w.id);
        }
        let mut all = Vec::new();
        walk(&snap.root, &mut all);
        for n in all {
            assert!(
                role::ALL.contains(&n.role.as_str()),
                "{name}: node {} has role {}",
                n.id,
                n.role
            );
            if let Some(sub) = n.attrs.get("AXSubrole").and_then(|v| v.as_str()) {
                assert!(
                    subrole::ALL.contains(&sub),
                    "{name}: node {} subrole {sub}",
                    n.id
                );
            }
        }
    }
}

#[test]
fn password_fields_carry_no_value() {
    for (p, snap) in snapshots() {
        let mut all = Vec::new();
        walk(&snap.root, &mut all);
        for n in all {
            if n.attrs.get("AXSubrole").and_then(|v| v.as_str()) == Some(subrole::AXSecureTextField)
            {
                for k in ["AXValue", "AXSelectedText", "AXNumberOfCharacters"] {
                    assert!(
                        !n.attrs.contains_key(k),
                        "{}: password node {} has {k}",
                        p.display(),
                        n.id
                    );
                }
            }
        }
    }
}
