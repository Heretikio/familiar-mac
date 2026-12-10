//! The snapshot format: a recorded AX tree of one app, the same JSON
//! `test-live --record` writes and FakeAx loads (DESIGN 19.5).
//!
//! ```json
//! {"app": {"pid": 812, "bundle_id": "com.apple.TextEdit", "name": "TextEdit"},
//!  "root": {"id": 1, "role": "AXApplication", "attrs": {"AXTitle": "TextEdit"},
//!    "children": [{"id": 2, "role": "AXWindow",
//!      "attrs": {"AXTitle": "Untitled 2", "AXFrame": [612, 140, 900, 700]},
//!      "actions": ["AXRaise"], "settable": [], "children": []}]}}
//! ```
//!
//! Attribute values: strings, numbers, booleans and null as themselves;
//! `AXFrame` as `[x, y, w, h]`; `AXPosition` and `AXSize` as `[a, b]`; names
//! ending in `Range` as `[location, length]`; other arrays as lists; element
//! references as `{"el": <id>}`; and the explicit forms `{"url": s}`,
//! `{"rect": [...]}`, `{"point": [...]}`, `{"size": [...]}`, `{"range": [...]}`,
//! `{"other": s}`. `AXRole`, `AXChildren` and `AXParent` come from the node
//! structure, not from `attrs`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{AxValue, Pid, Rect};

/// A recorded app.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub app: SnapshotApp,
    pub root: SnapNode,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SnapshotApp {
    pub pid: Pid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub name: String,
}

/// One element.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SnapNode {
    pub id: u64,
    pub role: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settable: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<SnapNode>,
}

impl SnapNode {
    /// A node with a role and nothing else.
    pub fn new(id: u64, role: &str) -> SnapNode {
        SnapNode {
            id,
            role: role.to_string(),
            attrs: BTreeMap::new(),
            actions: Vec::new(),
            settable: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn attr(mut self, name: &str, v: Value) -> SnapNode {
        self.attrs.insert(name.to_string(), v);
        self
    }

    pub fn action(mut self, name: &str) -> SnapNode {
        self.actions.push(name.to_string());
        self
    }

    pub fn settable(mut self, name: &str) -> SnapNode {
        self.settable.push(name.to_string());
        self
    }

    pub fn child(mut self, c: SnapNode) -> SnapNode {
        self.children.push(c);
        self
    }

    /// Every id in this subtree, depth first.
    pub fn ids(&self) -> Vec<u64> {
        let mut out = vec![self.id];
        for c in &self.children {
            out.extend(c.ids());
        }
        out
    }
}

impl Snapshot {
    pub fn from_json(s: &str) -> Result<Snapshot, String> {
        serde_json::from_str(s).map_err(|e| format!("invalid snapshot: {e}"))
    }

    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("snapshots serialize")
    }
}

fn hint(name: &str) -> Option<&'static str> {
    match name {
        "AXFrame" => Some("rect"),
        "AXPosition" => Some("point"),
        "AXSize" => Some("size"),
        n if n.ends_with("Range") => Some("range"),
        _ => None,
    }
}

fn nums<const N: usize>(v: &Value) -> Option<[f64; N]> {
    let a = v.as_array()?;
    if a.len() != N {
        return None;
    }
    let mut out = [0.0; N];
    for (o, x) in out.iter_mut().zip(a) {
        *o = x.as_f64()?;
    }
    Some(out)
}

fn shaped<E>(kind: &str, v: &Value) -> Option<AxValue<E>> {
    match kind {
        "rect" => nums::<4>(v).map(|a| AxValue::Rect(Rect::from(a))),
        "point" => nums::<2>(v).map(|a| AxValue::Point(a[0], a[1])),
        "size" => nums::<2>(v).map(|a| AxValue::Size(a[0], a[1])),
        "range" => nums::<2>(v).map(|a| AxValue::Range(a[0] as i64, a[1] as i64)),
        _ => None,
    }
}

/// Converts a snapshot value of attribute `name` into an AX value. `null` is
/// `None` (the attribute exists without a value); `el` maps a node id to an element.
pub fn json_to_value<E>(name: &str, v: &Value, el: &dyn Fn(u64) -> E) -> Option<AxValue<E>> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(AxValue::Bool(*b)),
        Value::Number(n) => Some(match n.as_i64() {
            Some(i) => AxValue::Int(i),
            None => AxValue::Float(n.as_f64().unwrap_or(0.0)),
        }),
        Value::String(s) => Some(AxValue::Str(s.clone())),
        Value::Array(items) => {
            if let Some(kind) = hint(name)
                && let Some(sv) = shaped(kind, v)
            {
                return Some(sv);
            }
            Some(AxValue::List(
                items
                    .iter()
                    .map(|x| json_to_value("", x, el).unwrap_or(AxValue::Other("null".into())))
                    .collect(),
            ))
        }
        Value::Object(o) if o.len() == 1 => {
            let (k, inner) = o.iter().next().expect("one entry");
            match k.as_str() {
                "el" => inner.as_u64().map(|id| AxValue::El(el(id))),
                "url" => inner.as_str().map(|s| AxValue::Url(s.to_string())),
                "other" => inner.as_str().map(|s| AxValue::Other(s.to_string())),
                kind => shaped(kind, inner),
            }
            .or_else(|| Some(AxValue::Other(v.to_string())))
        }
        Value::Object(_) => Some(AxValue::Other(v.to_string())),
    }
}

/// Converts an AX value of attribute `name` into its snapshot form; `id`
/// maps an element to its node id.
pub fn value_to_json<E>(name: &str, v: &AxValue<E>, id: &dyn Fn(&E) -> u64) -> Value {
    let bare = hint(name);
    match v {
        AxValue::Bool(b) => json!(b),
        AxValue::Int(i) => json!(i),
        AxValue::Float(f) => json!(f),
        AxValue::Str(s) => json!(s),
        AxValue::Url(s) => json!({ "url": s }),
        AxValue::Other(s) => json!({ "other": s }),
        AxValue::El(e) => json!({ "el": id(e) }),
        AxValue::List(l) => Value::Array(l.iter().map(|x| value_to_json("", x, id)).collect()),
        AxValue::Rect(r) => wrap(bare == Some("rect"), "rect", json!([r.x, r.y, r.w, r.h])),
        AxValue::Point(x, y) => wrap(bare == Some("point"), "point", json!([x, y])),
        AxValue::Size(w, h) => wrap(bare == Some("size"), "size", json!([w, h])),
        AxValue::Range(l, n) => wrap(bare == Some("range"), "range", json!([l, n])),
    }
}

fn wrap(bare: bool, kind: &str, v: Value) -> Value {
    if bare { v } else { json!({ kind: v }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: u64) -> u64 {
        id
    }

    #[test]
    fn values_convert_both_ways() {
        let cases = [
            ("AXTitle", json!("Save")),
            ("AXEnabled", json!(true)),
            ("AXNumberOfCharacters", json!(12)),
            ("AXValue", json!(0.5)),
            ("AXFrame", json!([612.0, 140.0, 900.0, 700.0])),
            ("AXPosition", json!([1.0, 2.0])),
            ("AXSize", json!([3.0, 4.0])),
            ("AXSelectedTextRange", json!([0, 5])),
            ("AXFocusedUIElement", json!({"el": 7})),
            ("AXURL", json!({"url": "https://example.com/"})),
            ("AXVisibleChildren", json!([{"el": 1}, {"el": 2}])),
            ("AXSomething", json!({"rect": [1.0, 2.0, 3.0, 4.0]})),
            ("AXWeird", json!({"other": "AXTextMarker"})),
        ];
        for (name, j) in cases {
            let v = json_to_value(name, &j, &el).unwrap();
            assert_eq!(value_to_json(name, &v, &|e| *e), j, "{name}");
        }
        assert_eq!(json_to_value::<u64>("AXValue", &Value::Null, &el), None);
        assert_eq!(
            json_to_value("AXFrame", &json!([612, 140, 900, 700]), &el),
            Some(AxValue::Rect(Rect::new(612.0, 140.0, 900.0, 700.0)))
        );
    }

    #[test]
    fn design_example_parses() {
        let s = r#"{"app": {"pid": 812, "bundle_id": "com.apple.TextEdit", "name": "TextEdit"},
          "root": {"id": 1, "role": "AXApplication", "attrs": {"AXTitle": "TextEdit"},
            "children": [{"id": 2, "role": "AXWindow", "attrs": {"AXTitle": "Untitled 2", "AXFrame": [612, 140, 900, 700]},
              "actions": ["AXRaise"], "settable": [], "children": []}]}}"#;
        let snap = Snapshot::from_json(s).unwrap();
        assert_eq!(snap.app.pid, 812);
        assert_eq!(snap.root.children[0].actions, vec!["AXRaise"]);
        assert_eq!(snap.root.ids(), vec![1, 2]);
        let again = Snapshot::from_json(&snap.to_json_pretty()).unwrap();
        assert_eq!(again, snap);
    }
}
