//! Recording an app's AX tree as a snapshot (the format FakeAx loads, DESIGN
//! 19.5), for `test-live --record` (DESIGN 15.3). Generic over [`AxBackend`]:
//! the app records through LiveAx with its own grant, fm-atspi-record
//! through the Linux backend, and the tests here record from FakeAx, so the
//! walk is checked without any permission. (Moved here from fm-ax-live by
//! the Linux scaffold, unchanged, so both backends share it.)
//!
//! Password fields never keep a value or selected text, whatever the backend
//! returns (DESIGN 6.3, 10.4).

use std::collections::HashMap;

use crate::names::{attr, role, subrole};
use crate::snapshot::{SnapNode, Snapshot, SnapshotApp, value_to_json};
use crate::{AxBackend, AxErr, AxValue};

/// Attributes a recording keeps (besides the role and the children, which the
/// node structure carries).
pub const RECORD_ATTRS: &[&str] = &[
    attr::AXSubrole,
    attr::AXRoleDescription,
    attr::AXTitle,
    attr::AXDescription,
    attr::AXValue,
    attr::AXHelp,
    attr::AXPlaceholderValue,
    attr::AXIdentifier,
    attr::AXEnabled,
    attr::AXFocused,
    attr::AXSelected,
    attr::AXExpanded,
    attr::AXFrame,
    attr::AXMain,
    attr::AXMinimized,
    attr::AXModal,
    attr::AXURL,
    attr::AXTitleUIElement,
    attr::AXDefaultButton,
    attr::AXCancelButton,
    attr::AXFocusedUIElement,
    attr::AXMenuItemCmdChar,
    attr::AXMenuItemCmdModifiers,
    attr::AXMenuItemMarkChar,
    attr::AXMinValue,
    attr::AXMaxValue,
    attr::AXNumberOfCharacters,
];

/// Attributes checked for settability (one round trip each, so only these).
const SETTABLE_CHECKED: &[&str] = &[attr::AXValue, attr::AXSelectedText, attr::AXFocused];

/// Limits of one recording.
#[derive(Debug, Clone, Copy)]
pub struct RecordLimits {
    pub max_nodes: usize,
    pub max_depth: usize,
}

impl Default for RecordLimits {
    fn default() -> RecordLimits {
        RecordLimits {
            max_nodes: 3000,
            max_depth: 40,
        }
    }
}

/// What a recording produced.
#[derive(Debug, Clone)]
pub struct Recording {
    pub snapshot: Snapshot,
    /// True when a limit cut the walk short.
    pub truncated: bool,
}

/// An element waiting to be read: its parent's index, its depth, and its
/// role when already known.
struct Pending<E> {
    el: E,
    parent: Option<usize>,
    depth: usize,
    role: Option<String>,
}

struct Raw<E> {
    role: String,
    values: Vec<(&'static str, AxValue<E>)>,
    actions: Vec<String>,
    settable: Vec<String>,
    children: Vec<usize>,
}

/// Records the tree of `app.pid` through `ax`.
pub fn record<B: AxBackend>(
    ax: &B,
    app: SnapshotApp,
    limits: RecordLimits,
) -> Result<Recording, AxErr> {
    let root = ax.app_element(app.pid);
    let mut raws: Vec<Raw<B::El>> = Vec::new();
    let mut index: HashMap<B::El, usize> = HashMap::new();
    let mut truncated = false;
    // The root must be readable; anything below that fails is skipped.
    let root_role = ax
        .attr(&root, attr::AXRole)?
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| role::AXApplication.to_string());
    let mut stack: Vec<Pending<B::El>> = vec![Pending {
        el: root,
        parent: None,
        depth: 0,
        role: Some(root_role),
    }];
    while let Some(Pending {
        el,
        parent,
        depth,
        role: known_role,
    }) = stack.pop()
    {
        if index.contains_key(&el) {
            continue;
        }
        if raws.len() >= limits.max_nodes {
            truncated = true;
            break;
        }
        let Ok(raw) = read_node(ax, &el, known_role) else {
            continue;
        };
        let kids = match ax.attr(&el, attr::AXChildren) {
            Ok(Some(AxValue::List(l))) => l
                .into_iter()
                .filter_map(|v| match v {
                    AxValue::El(e) => Some(e),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let i = raws.len();
        raws.push(raw);
        index.insert(el, i);
        if let Some(p) = parent {
            raws[p].children.push(i);
        }
        if depth + 1 > limits.max_depth {
            truncated |= !kids.is_empty();
            continue;
        }
        // Reverse so the first child is walked first.
        for k in kids.into_iter().rev() {
            stack.push(Pending {
                el: k,
                parent: Some(i),
                depth: depth + 1,
                role: None,
            });
        }
    }
    let id_of = |e: &B::El| index.get(e).map(|i| *i as u64 + 1);
    let snapshot = Snapshot {
        app,
        root: build(&raws, 0, &id_of),
    };
    Ok(Recording {
        snapshot,
        truncated,
    })
}

fn read_node<B: AxBackend>(
    ax: &B,
    el: &B::El,
    known_role: Option<String>,
) -> Result<Raw<B::El>, AxErr> {
    let role = match known_role {
        Some(r) => r,
        None => ax
            .attr(el, attr::AXRole)?
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| role::AXUnknown.to_string()),
    };
    let got = ax.attrs(el, RECORD_ATTRS)?;
    let secure = got
        .first()
        .and_then(|v| v.as_ref())
        .and_then(|v| v.as_str())
        == Some(subrole::AXSecureTextField);
    let mut values = Vec::new();
    for (name, v) in RECORD_ATTRS.iter().zip(got) {
        if secure && (*name == attr::AXValue || *name == attr::AXSelectedText) {
            continue;
        }
        if let Some(v) = v {
            values.push((*name, v));
        }
    }
    let actions = ax.action_names(el).unwrap_or_default();
    let mut settable = Vec::new();
    for name in SETTABLE_CHECKED {
        if ax.settable(el, name).unwrap_or(false) {
            settable.push(name.to_string());
        }
    }
    Ok(Raw {
        role,
        values,
        actions,
        settable,
        children: Vec::new(),
    })
}

fn build<E>(raws: &[Raw<E>], i: usize, id_of: &dyn Fn(&E) -> Option<u64>) -> SnapNode {
    let r = &raws[i];
    let mut n = SnapNode::new(i as u64 + 1, &r.role);
    for (name, v) in &r.values {
        if !refs_known(v, id_of) {
            // An element outside the recorded tree cannot be referenced.
            continue;
        }
        let j = value_to_json(name, v, &|e| id_of(e).unwrap_or(0));
        n = n.attr(name, j);
    }
    n.actions = r.actions.clone();
    n.settable = r.settable.clone();
    n.children = r.children.iter().map(|c| build(raws, *c, id_of)).collect();
    n
}

fn refs_known<E>(v: &AxValue<E>, id_of: &dyn Fn(&E) -> Option<u64>) -> bool {
    match v {
        AxValue::El(e) => id_of(e).is_some(),
        AxValue::List(l) => l.iter().all(|x| refs_known(x, id_of)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeAx;

    const TEXTEDIT: &str = include_str!("../../fm-ax-api/testdata/textedit.json");

    fn shape(n: &SnapNode, out: &mut Vec<String>) {
        let title = n
            .attrs
            .get("AXTitle")
            .or_else(|| n.attrs.get("AXDescription"))
            .map(|v| v.to_string())
            .unwrap_or_default();
        out.push(format!("{} {} {}", n.role, title, n.children.len()));
        for c in &n.children {
            shape(c, out);
        }
    }

    #[test]
    fn a_recording_of_a_fake_tree_has_the_same_shape() {
        let original = Snapshot::from_json(TEXTEDIT).unwrap();
        let fake = FakeAx::from_snapshot(original.clone()).unwrap();
        let rec = record(&fake, original.app.clone(), RecordLimits::default()).unwrap();
        assert!(!rec.truncated);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        shape(&original.root, &mut a);
        shape(&rec.snapshot.root, &mut b);
        assert_eq!(a, b);
        // The recording loads back into FakeAx.
        let again =
            FakeAx::from_snapshot(Snapshot::from_json(&rec.snapshot.to_json_pretty()).unwrap());
        assert!(again.is_ok());
        // Actions and frames survive.
        let json = rec.snapshot.to_json_pretty();
        assert!(
            json.contains("AXPress") && json.contains("AXFrame"),
            "{json}"
        );
    }

    #[test]
    fn password_values_are_never_recorded() {
        let original = Snapshot::from_json(TEXTEDIT).unwrap();
        let fake = FakeAx::from_snapshot(original.clone()).unwrap();
        // Give the password field a value the recorder must drop.
        let id = fake
            .with_tree(|t| t.find_by_text("Password"))
            .expect("password field");
        fake.with_tree(|t| {
            t.set(id, "AXSubrole", "AXSecureTextField".into());
            t.set(id, "AXValue", "hunter2".into());
        });
        let rec = record(&fake, original.app, RecordLimits::default()).unwrap();
        let json = rec.snapshot.to_json_pretty();
        assert!(!json.contains("hunter2"), "{json}");
        assert!(json.contains("AXSecureTextField"));
    }

    #[test]
    fn limits_cut_the_walk_and_say_so() {
        let original = Snapshot::from_json(TEXTEDIT).unwrap();
        let fake = FakeAx::from_snapshot(original.clone()).unwrap();
        let rec = record(
            &fake,
            original.app.clone(),
            RecordLimits {
                max_nodes: 3,
                max_depth: 40,
            },
        )
        .unwrap();
        assert!(rec.truncated);
        assert_eq!(rec.snapshot.root.ids().len(), 3);
        let rec = record(
            &fake,
            original.app,
            RecordLimits {
                max_nodes: 100,
                max_depth: 1,
            },
        )
        .unwrap();
        assert!(rec.truncated);
        assert!(
            rec.snapshot
                .root
                .children
                .iter()
                .all(|c| c.children.is_empty())
        );
    }

    #[test]
    fn an_unknown_app_fails() {
        let fake = FakeAx::new();
        let app = SnapshotApp {
            pid: 4242,
            bundle_id: None,
            name: "Nothing".into(),
        };
        assert!(record(&fake, app, RecordLimits::default()).is_err());
    }
}
