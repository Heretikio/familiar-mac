//! The Familiar browser extension's bridge, seen from Familiar for Mac
//! (DESIGN 10.3, 10.4, 14.4; M5 contract item 6): where its socket is, the
//! lines a bridge client sends and reads, and how the app picks the browser
//! session that serves the same agent as one of its own sessions.
//!
//! Where the socket is follows the browser repo's `host/endpoint.js`
//! exactly, because every process on the bridge must compute the same
//! address: `FAMILIAR_PIPE`, else the `pipe` field of `config.json` in the
//! browser's config folder (`FAMILIAR_CONFIG_DIR`, else
//! `~/.config/familiar`, else the folder before the rename,
//! `~/.config/open-claude-in-chrome`, which the host copies over on first
//! use), else `<os.tmpdir()>/familiar-<uid>/bridge.sock`. Node's
//! `os.tmpdir()` is `TMPDIR` without a trailing slash, else `/tmp`.
//!
//! The native host is started by the browser, which LaunchServices started,
//! so its `TMPDIR` is the per-user confstr folder. Familiar for Mac is
//! started the same way, so normally both agree; doctor checks that they do
//! (the app tries its own `TMPDIR` first, then the confstr folder).
//!
//! The wire is newline-delimited JSON: `client_hello` (answered by
//! `client_ack`), then `tool_request {id, tool, args}` lines, answered by
//! `tool_response {id, result}` or `tool_error {id, error}`; `tool_cancel
//! {id}` withdraws a request. A client that says `client: "familiar-mac"`
//! gets `window_map {}` for every window (the host stamps the kind on its
//! requests; a request cannot claim it).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The kind Familiar for Mac's bridge connections announce.
pub const MAC_CLIENT: &str = "familiar-mac";
/// The name shown for them.
pub const MAC_CLIENT_NAME: &str = "Familiar for Mac";
/// Overrides the bridge address (the browser repo's rule, first).
pub const PIPE_ENV: &str = "FAMILIAR_PIPE";
/// Moves the browser product's config folder (tests, a second install).
pub const CONFIG_DIR_ENV: &str = "FAMILIAR_CONFIG_DIR";
/// The config folder before the rename.
pub const LEGACY_CONFIG_NAME: &str = "open-claude-in-chrome";
/// The prefix of `mac_batch` items that run as browser tools.
pub const BATCH_PREFIX: &str = "familiar.";

/// Where a bridge address came from.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PathSource {
    /// `FAMILIAR_PIPE` in the process environment.
    Env,
    /// The `pipe` field of the browser's `config.json`.
    Config,
    /// This process's `TMPDIR`.
    Tmpdir,
    /// The per-user confstr temp folder (what a LaunchServices launch gets).
    UserTemp,
}

impl PathSource {
    pub fn as_str(self) -> &'static str {
        match self {
            PathSource::Env => "FAMILIAR_PIPE",
            PathSource::Config => "config.json pipe",
            PathSource::Tmpdir => "TMPDIR",
            PathSource::UserTemp => "the per-user temp folder",
        }
    }
}

/// One address to try.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub source: PathSource,
}

/// What the address depends on, read once from the process or given by a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeEnv {
    pub home: PathBuf,
    /// `FAMILIAR_PIPE`, when set and not empty.
    pub pipe: Option<String>,
    /// `FAMILIAR_CONFIG_DIR`, when set and not empty.
    pub config_dir: Option<PathBuf>,
    /// `TMPDIR`, when set and not empty.
    pub tmpdir: Option<String>,
    /// The per-user confstr temp folder.
    pub user_temp: PathBuf,
    pub uid: u32,
}

impl BridgeEnv {
    /// This process's environment, with `home` from [`crate::paths::Env`].
    pub fn from_process(home: &Path, user_temp: &Path) -> BridgeEnv {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        BridgeEnv {
            home: home.to_path_buf(),
            pipe: var(PIPE_ENV),
            config_dir: var(CONFIG_DIR_ENV).map(PathBuf::from),
            tmpdir: var("TMPDIR"),
            user_temp: user_temp.to_path_buf(),
            // SAFETY: getuid has no preconditions and cannot fail.
            uid: unsafe { libc::getuid() },
        }
    }

    /// The browser product's config folder as `host/endpoint.js` finds it.
    pub fn config_dir(&self) -> PathBuf {
        if let Some(d) = &self.config_dir {
            return d.clone();
        }
        let dir = self.home.join(".config").join("familiar");
        let legacy = self.home.join(".config").join(LEGACY_CONFIG_NAME);
        if !dir.exists() && legacy.exists() {
            // The host copies the old folder over the first time it runs;
            // until then the old one holds the settings.
            return legacy;
        }
        dir
    }

    /// The `pipe` field of `config.json`, when it is a non-empty string.
    pub fn config_pipe(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.config_dir().join("config.json")).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v.get("pipe")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(String::from)
    }

    /// `<tmp>/familiar-<uid>/bridge.sock` for a temp folder.
    pub fn socket_under(&self, tmp: &str) -> PathBuf {
        PathBuf::from(node_tmpdir(Some(tmp)))
            .join(format!("familiar-{}", self.uid))
            .join("bridge.sock")
    }

    /// The addresses this process tries, in order, without duplicates:
    /// `FAMILIAR_PIPE`, the config `pipe`, then the default under its own
    /// `TMPDIR` and under the confstr folder.
    pub fn candidates(&self) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        let mut push = |path: PathBuf, source: PathSource| {
            if !out.iter().any(|c| c.path == path) {
                out.push(Candidate { path, source });
            }
        };
        if let Some(p) = &self.pipe {
            push(PathBuf::from(p), PathSource::Env);
        }
        if let Some(p) = self.config_pipe() {
            push(PathBuf::from(p), PathSource::Config);
        }
        let own = self.tmpdir.clone().unwrap_or_else(|| "/tmp".to_string());
        push(self.socket_under(&own), PathSource::Tmpdir);
        let user = self.user_temp.to_string_lossy().into_owned();
        push(self.socket_under(&user), PathSource::UserTemp);
        out
    }

    /// The address the browser's native host uses: it is started by the
    /// browser, so it has no `FAMILIAR_PIPE` of ours and the confstr folder
    /// as its `TMPDIR`. The config `pipe` still wins.
    pub fn host_path(&self) -> Candidate {
        match self.config_pipe() {
            Some(p) => Candidate {
                path: PathBuf::from(p),
                source: PathSource::Config,
            },
            None => Candidate {
                path: self.socket_under(&self.user_temp.to_string_lossy()),
                source: PathSource::UserTemp,
            },
        }
    }
}

/// Node's `os.tmpdir()` for a `TMPDIR` value: the value without one
/// trailing slash, `/tmp` when unset or empty.
pub fn node_tmpdir(tmpdir: Option<&str>) -> String {
    let t = tmpdir.filter(|t| !t.is_empty()).unwrap_or("/tmp");
    if t.len() > 1 && t.ends_with('/') {
        t[..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// The opening line of a bridge connection. `session` is the browser
/// session the requests run as; `ppid` is left out so another lookup never
/// pairs an agent with this connection.
pub fn client_hello(session: &str, pid: u32) -> Value {
    json!({
        "type": "client_hello",
        "session": session,
        "name": MAC_CLIENT_NAME,
        "pid": pid,
        "client": MAC_CLIENT,
    })
}

/// One request line.
pub fn tool_request(id: u64, tool: &str, args: &Value) -> Value {
    json!({ "id": id, "type": "tool_request", "tool": tool, "args": args })
}

/// Withdraws a request nobody waits for any more.
pub fn tool_cancel(id: u64) -> Value {
    json!({ "id": id, "type": "tool_cancel" })
}

/// An answer to a request.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// `tool_response`: an MCP tool result.
    Result(Value),
    /// `tool_error`: the host or the browser failed the request.
    Error(String),
}

/// The request id and answer of a line, when it answers a request (a
/// `client_ack` or a notice is not an answer).
pub fn parse_reply(line: &str) -> Option<(u64, Reply)> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let id = match v.get("id")? {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.parse().ok()?,
        _ => return None,
    };
    match v.get("type").and_then(Value::as_str) {
        Some("tool_error") => Some((
            id,
            Reply::Error(
                v.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("the browser reported a failure without details")
                    .to_string(),
            ),
        )),
        Some("client_ack") => None,
        _ => Some((
            id,
            Reply::Result(v.get("result").cloned().unwrap_or(Value::Null)),
        )),
    }
}

/// The text of an MCP tool result (its text blocks, one per line).
pub fn result_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|c| {
            c.iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// True when an MCP tool result is an error (flagged, or text that starts
/// with `Error`, the way the browser's tools answer).
pub fn result_is_error(result: &Value) -> bool {
    result.get("isError").and_then(Value::as_bool) == Some(true)
        || result_text(result).starts_with("Error")
}

/// The JSON an extension tool answered as its text (`window_map`,
/// `clients_list`), or `None` when it answered an error.
pub fn result_json(result: &Value) -> Option<Value> {
    if result_is_error(result) {
        return None;
    }
    serde_json::from_str(&result_text(result)).ok()
}

/// One entry of `clients_list`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BridgeClient {
    pub client_id: Value,
    pub session: Option<String>,
    pub name: Option<String>,
    pub pid: Option<i64>,
    pub ppid: Option<i64>,
    pub client: Option<String>,
    pub bypass: bool,
    pub connected_at: Option<i64>,
    #[serde(rename = "self")]
    pub is_self: bool,
}

/// The clients of a `clients_list` answer (an MCP result whose text is
/// `{"clients": [...]}`).
pub fn parse_clients(result: &Value) -> Vec<BridgeClient> {
    result_json(result)
        .and_then(|v| v.get("clients").cloned())
        .and_then(|c| serde_json::from_value(c).ok())
        .unwrap_or_default()
}

/// The browser session that serves the same agent: the one whose session
/// id is `hint` (a helper the browser's own MCP server spawned carries its
/// session in `FAMILIAR_SESSION`), else the newest whose `ppid` is the
/// first of `agents` that has one (the agent, then its ancestors). Our own
/// connections (`client: "familiar-mac"`) never count.
pub fn pick_session(
    clients: &[BridgeClient],
    hint: Option<&str>,
    agents: &[i32],
) -> Option<String> {
    let mine = |c: &&BridgeClient| c.client.as_deref() != Some(MAC_CLIENT) && !c.is_self;
    if let Some(h) = hint
        && let Some(c) = clients
            .iter()
            .filter(mine)
            .find(|c| c.session.as_deref() == Some(h))
    {
        return c.session.clone();
    }
    for a in agents.iter().filter(|a| **a > 1) {
        let best = clients
            .iter()
            .filter(mine)
            .filter(|c| c.ppid == Some(i64::from(*a)) && c.session.is_some())
            .max_by_key(|c| c.connected_at.unwrap_or(0));
        if let Some(c) = best {
            return c.session.clone();
        }
    }
    None
}

/// A browser tool name a batch item may name after `familiar.`.
pub fn is_tool_name(s: &str) -> bool {
    let mut b = s.bytes();
    matches!(b.next(), Some(c) if c.is_ascii_lowercase())
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

/// The browser tool of a `familiar.<tool>` batch item name.
pub fn batch_tool(name: &str) -> Option<&str> {
    name.strip_prefix(BATCH_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(dir: &Path) -> BridgeEnv {
        BridgeEnv {
            home: dir.join("home"),
            pipe: None,
            config_dir: None,
            tmpdir: Some("/var/folders/ab/xyz/T/".into()),
            user_temp: PathBuf::from("/var/folders/ab/xyz/T/"),
            uid: 501,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let d = base.join(format!("fm-proto-bridge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn node_tmpdir_strips_one_trailing_slash() {
        assert_eq!(
            node_tmpdir(Some("/var/folders/ab/xyz/T/")),
            "/var/folders/ab/xyz/T"
        );
        assert_eq!(node_tmpdir(Some("/tmp")), "/tmp");
        assert_eq!(node_tmpdir(Some("/")), "/");
        assert_eq!(node_tmpdir(None), "/tmp");
        assert_eq!(node_tmpdir(Some("")), "/tmp");
    }

    #[test]
    fn the_default_is_the_temp_folder_rule_of_endpoint_js() {
        let d = scratch("default");
        let e = env(&d);
        let c = e.candidates();
        // TMPDIR and the confstr folder are the same here: one candidate.
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(
            c[0].path,
            PathBuf::from("/var/folders/ab/xyz/T/familiar-501/bridge.sock")
        );
        assert_eq!(e.host_path().path, c[0].path);
        assert_eq!(e.host_path().source, PathSource::UserTemp);
    }

    #[test]
    fn a_different_tmpdir_is_tried_first_then_the_confstr_folder() {
        let d = scratch("tmpdir");
        let mut e = env(&d);
        e.tmpdir = Some("/private/tmp/agent/".into());
        let c = e.candidates();
        assert_eq!(c.len(), 2);
        assert_eq!(
            c[0].path,
            PathBuf::from("/private/tmp/agent/familiar-501/bridge.sock")
        );
        assert_eq!(c[0].source, PathSource::Tmpdir);
        assert_eq!(c[1].source, PathSource::UserTemp);
        // The host is started by the browser: the confstr folder.
        assert_eq!(e.host_path().path, c[1].path);
        e.tmpdir = None;
        assert_eq!(
            e.candidates()[0].path,
            PathBuf::from("/tmp/familiar-501/bridge.sock")
        );
    }

    #[test]
    fn env_and_config_pipe_win_in_that_order() {
        let d = scratch("config");
        let mut e = env(&d);
        let cfg = d.join("home/.config/familiar");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("config.json"), r#"{"pipe": "/tmp/custom.sock"}"#).unwrap();
        assert_eq!(e.host_path().path, PathBuf::from("/tmp/custom.sock"));
        assert_eq!(e.candidates()[0].source, PathSource::Config);
        e.pipe = Some("/tmp/env.sock".into());
        let c = e.candidates();
        assert_eq!(c[0].path, PathBuf::from("/tmp/env.sock"));
        assert_eq!(c[1].path, PathBuf::from("/tmp/custom.sock"));
        // The host does not have our FAMILIAR_PIPE.
        assert_eq!(e.host_path().path, PathBuf::from("/tmp/custom.sock"));
        // FAMILIAR_CONFIG_DIR moves the folder.
        e.config_dir = Some(d.join("elsewhere"));
        assert_eq!(e.config_pipe(), None);
    }

    #[test]
    fn the_legacy_folder_is_read_until_the_host_copies_it() {
        let d = scratch("legacy");
        let e = env(&d);
        let old = d.join("home/.config").join(LEGACY_CONFIG_NAME);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("config.json"), r#"{"pipe": "/tmp/old.sock"}"#).unwrap();
        assert_eq!(e.config_pipe().as_deref(), Some("/tmp/old.sock"));
        std::fs::create_dir_all(d.join("home/.config/familiar")).unwrap();
        assert_eq!(e.config_pipe(), None);
    }

    #[test]
    fn hello_and_request_lines() {
        let h = client_hello("abc", 812);
        assert_eq!(h["type"], "client_hello");
        assert_eq!(h["client"], MAC_CLIENT);
        assert_eq!(h["session"], "abc");
        assert!(h.get("ppid").is_none());
        let r = tool_request(3, "window_map", &json!({}));
        assert_eq!(
            r,
            json!({"id": 3, "type": "tool_request", "tool": "window_map", "args": {}})
        );
        assert_eq!(tool_cancel(3), json!({"id": 3, "type": "tool_cancel"}));
    }

    #[test]
    fn replies_are_matched_by_id() {
        assert_eq!(parse_reply(r#"{"type":"client_ack","clientId":"4"}"#), None);
        assert_eq!(parse_reply(r#"{"type":"recording_complete"}"#), None);
        let (id, r) = parse_reply(
            r#"{"id":7,"type":"tool_response","result":{"content":[{"type":"text","text":"ok"}]}}"#,
        )
        .unwrap();
        assert_eq!(id, 7);
        let Reply::Result(v) = r else { panic!() };
        assert_eq!(result_text(&v), "ok");
        assert!(!result_is_error(&v));
        let (id, r) =
            parse_reply(r#"{"id":"8","type":"tool_error","error":"no browser"}"#).unwrap();
        assert_eq!((id, r), (8, Reply::Error("no browser".into())));
        let err = json!({"content":[{"type":"text","text":"Error [tab_not_shown]: x"}]});
        assert!(result_is_error(&err));
        assert_eq!(result_json(&err), None);
    }

    fn client(session: &str, ppid: i64, at: i64, kind: Option<&str>) -> BridgeClient {
        BridgeClient {
            session: Some(session.into()),
            ppid: Some(ppid),
            connected_at: Some(at),
            client: kind.map(String::from),
            ..BridgeClient::default()
        }
    }

    #[test]
    fn the_session_is_picked_by_hint_then_by_the_agent_pid() {
        let list = vec![
            client("other", 900, 5, None),
            client("old", 812, 1, None),
            client("new", 812, 9, None),
            client("mine", 812, 20, Some(MAC_CLIENT)),
        ];
        assert_eq!(
            pick_session(&list, Some("other"), &[812]).as_deref(),
            Some("other")
        );
        assert_eq!(
            pick_session(&list, Some("nope"), &[812]).as_deref(),
            Some("new")
        );
        assert_eq!(
            pick_session(&list, None, &[700, 812]).as_deref(),
            Some("new")
        );
        assert_eq!(pick_session(&list, None, &[700]), None);
        // Our own connection is never the answer, even by hint.
        assert_eq!(pick_session(&list, Some("mine"), &[]), None);
        assert_eq!(pick_session(&list, None, &[1]), None);
        let parsed = parse_clients(
            &json!({"content": [{"type": "text", "text": r#"{"clients":[{"clientId":"1","session":"s","name":null,"pid":5,"ppid":812,"client":null,"bypass":false,"connectedAt":3,"self":true}]}"#}]}),
        );
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].is_self);
        assert_eq!(parsed[0].ppid, Some(812));
    }

    #[test]
    fn batch_tool_names() {
        assert_eq!(batch_tool("familiar.navigate"), Some("navigate"));
        assert_eq!(batch_tool("mac_press"), None);
        assert!(is_tool_name("read_page"));
        assert!(!is_tool_name(""));
        assert!(!is_tool_name("Navigate"));
        assert!(!is_tool_name("a-b"));
        assert!(!is_tool_name("1abc"));
    }
}
