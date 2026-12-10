//! `familiar-desktop-app --fake-backend` end to end, on every system: the
//! real binary on a scratch HOME and socket, spoken to with the helper's
//! wire protocol (hello, then MCP JSON-RPC). Covers serving on its own
//! socket and on a socket passed the systemd way, pause by SIGUSR1, stop
//! by SIGTERM, the Linux refused table (Settings panels, password managers,
//! the shell) and password fields under any settings.

use std::collections::BTreeMap;
use std::io::BufReader;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use fm_proto::wire::{Frame, Hello, HelloKind, PROTO, read_line, write_line};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_familiar-desktop-app");

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// A short scratch folder (socket paths must fit in 104 bytes).
fn scratch(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let base = std::env::var_os("FM_TEST_SCRATCH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("fld");
    let d = base.join(format!(
        "{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("home")).unwrap();
    std::fs::create_dir_all(d.join("run")).unwrap();
    d
}

fn until(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Daemon {
    child: Child,
    dir: PathBuf,
    sock: PathBuf,
}

impl Daemon {
    fn command(dir: &Path, sock: &Path, snapshot: &str) -> Command {
        let mut c = Command::new(BIN);
        c.arg("--fake-backend")
            .arg(data(snapshot))
            .env("HOME", dir.join("home"))
            .env("XDG_RUNTIME_DIR", dir.join("run"))
            .env("FAMILIAR_MAC_SOCK", sock)
            .env_remove("LISTEN_PID")
            .env_remove("LISTEN_FDS")
            .env_remove("FAMILIAR_SESSION")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    fn wait_ready(child: Child, dir: PathBuf, sock: PathBuf) -> Daemon {
        let mut d = Daemon { child, dir, sock };
        until("the daemon to listen", Duration::from_secs(20), || {
            if let Ok(Some(st)) = d.child.try_wait() {
                panic!("the daemon exited early: {st}; log:\n{}", d.log());
            }
            UnixStream::connect(&d.sock).is_ok()
        });
        d
    }

    /// The daemon binding its own socket (a dev run).
    fn start(name: &str, snapshot: &str) -> Daemon {
        Daemon::start_in(scratch(name), snapshot)
    }

    fn start_in(dir: PathBuf, snapshot: &str) -> Daemon {
        let sock = dir.join("run").join("d.sock");
        let child = Daemon::command(&dir, &sock, snapshot).spawn().unwrap();
        Daemon::wait_ready(child, dir, sock)
    }

    /// The daemon started the way systemd starts it: the listening socket
    /// as fd 3, `LISTEN_FDS=1` and `LISTEN_PID` naming the daemon.
    fn start_activated(name: &str, snapshot: &str) -> (Daemon, UnixListener) {
        let dir = scratch(name);
        let sock = dir.join("run").join("a.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let fd: RawFd = listener.as_raw_fd();
        // `sh` sets LISTEN_PID to its own pid and execs the daemon, which
        // keeps the pid, as systemd does after its fork.
        let mut c = Command::new("/bin/sh");
        c.arg("-c")
            .arg("LISTEN_PID=$$; LISTEN_FDS=1; export LISTEN_PID LISTEN_FDS; exec \"$0\" \"$@\"")
            .arg(BIN)
            .arg("--fake-backend")
            .arg(data(snapshot))
            .env("HOME", dir.join("home"))
            .env("XDG_RUNTIME_DIR", dir.join("run"))
            // A different path: the daemon must use the passed socket, not bind this one.
            .env("FAMILIAR_MAC_SOCK", dir.join("run").join("unused.sock"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only dup2 and fcntl (async-signal-safe) run in the child.
        unsafe {
            c.pre_exec(move || {
                if fd == 3 {
                    if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                } else if libc::dup2(fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = c.spawn().unwrap();
        (Daemon::wait_ready(child, dir, sock), listener)
    }

    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    fn signal(&self, sig: libc::c_int) {
        // SAFETY: signalling our own child.
        assert_eq!(unsafe { libc::kill(self.pid(), sig) }, 0);
    }

    fn log(&self) -> String {
        let logs = self.dir.join("home/.local/state/familiar");
        let mut out = String::new();
        for sub in ["linux-dev", "mac-dev"] {
            if let Ok(s) = std::fs::read_to_string(logs.join(sub).join("app.log")) {
                out.push_str(&s);
            }
        }
        if out.is_empty() {
            // The Mac layout puts logs under ~/Library/Logs.
            if let Ok(rd) = std::fs::read_dir(self.dir.join("home/Library/Logs")) {
                for e in rd.flatten() {
                    if let Ok(s) = std::fs::read_to_string(e.path().join("app.log")) {
                        out.push_str(&s);
                    }
                }
            }
        }
        out
    }

    /// Waits for the process to exit and returns its code.
    fn wait_exit(&mut self) -> i32 {
        let t0 = Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st.code().unwrap_or(-1);
            }
            assert!(
                t0.elapsed() < Duration::from_secs(20),
                "the daemon did not exit; log:\n{}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Client {
    w: UnixStream,
    r: BufReader<UnixStream>,
    next: u64,
}

impl Client {
    fn connect(sock: &Path, kind: HelloKind) -> Client {
        let s = UnixStream::connect(sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut w = s.try_clone().unwrap();
        let hello = Hello {
            proto: PROTO,
            kind,
            helper_version: fm_proto::VERSION.into(),
            initialize: json!({}),
            env: BTreeMap::new(),
            cwd: "/".into(),
        };
        write_line(&mut w, &Frame::Hello(hello).to_line()).unwrap();
        let mut r = BufReader::new(s);
        let line = read_line(&mut r).unwrap().expect("a hello answer");
        match Frame::parse(&line).unwrap() {
            Frame::HelloAck(a) => assert_eq!(a.proto, PROTO),
            other => panic!("expected hello_ack, got {other:?}"),
        }
        Client { w, r, next: 1 }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        write_line(&mut self.w, &msg.to_string()).unwrap();
        loop {
            let line = read_line(&mut self.r).unwrap().expect("an answer");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(id) {
                return v;
            }
        }
    }

    /// A tool call's text and whether it is an error.
    fn call(&mut self, name: &str, args: Value) -> (String, bool) {
        let v = self.request("tools/call", json!({"name": name, "arguments": args}));
        let r = &v["result"];
        let text = r["content"]
            .as_array()
            .map(|c| {
                c.iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_else(|| v.to_string());
        (text, r["isError"] == json!(true))
    }
}

fn tool(base: &str) -> String {
    fm_proto::os::tool(base)
}

#[test]
fn serves_the_tools_on_its_own_socket_and_stops_on_sigterm() {
    let mut d = Daemon::start("own", "fixture.json");
    let mut c = Client::connect(&d.sock, HelloKind::Mcp);
    let list = c.request("tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&tool("read").as_str()), "{names:?}");
    assert!(
        names
            .iter()
            .all(|n| n.starts_with(fm_proto::os::TOOL_PREFIX))
    );
    let (text, err) = c.call(&tool("read"), json!({"app": "Familiar Fixture"}));
    assert!(!err, "{text}");
    assert!(
        text.contains("Remember me") && text.contains("Ada"),
        "{text}"
    );

    // Status for the command line: the fake backend, a dev build, this socket.
    let mut admin = Client::connect(&d.sock, HelloKind::Cli);
    let s = admin.request("familiar/status", json!({}));
    let s = &s["result"];
    assert_eq!(s["backend"], "fake", "{s}");
    assert_eq!(s["variant"], "dev");
    assert_eq!(s["socket"], d.sock.to_string_lossy().as_ref());
    assert_eq!(s["grants"]["accessibility"], true);
    assert_eq!(s["paused"], false);
    drop(admin);

    // SIGTERM: the session is ended in the audit, the socket file removed
    // (the daemon bound it), exit 0.
    d.signal(libc::SIGTERM);
    assert_eq!(d.wait_exit(), 0);
    assert!(!d.sock.exists(), "its own socket is removed");
    let log = d.log();
    assert!(log.contains("startup: ready"), "{log}");
    assert!(log.contains("stopping"), "{log}");
    let audits = d.dir.join("home/.config/familiar/audits");
    let ended = std::fs::read_dir(&audits)
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("mac-session.json")).ok())
        .any(|m| m.contains("\"ended\""));
    assert!(ended, "the session's audit header says it ended");
}

#[test]
fn sigusr1_switches_pause() {
    let d = Daemon::start("pause", "fixture.json");
    let mut c = Client::connect(&d.sock, HelloKind::Mcp);
    let args = json!({"app": "Familiar Fixture"});
    assert!(!c.call(&tool("read"), args.clone()).1);
    d.signal(libc::SIGUSR1);
    let mut paused = (String::new(), false);
    until("pause", Duration::from_secs(10), || {
        paused = c.call(&tool("read"), args.clone());
        paused.1
    });
    assert!(paused.0.starts_with("Error [paused]"), "{}", paused.0);
    d.signal(libc::SIGUSR1);
    until("resume", Duration::from_secs(10), || {
        !c.call(&tool("read"), args.clone()).1
    });
    let log = d.log();
    assert!(log.contains("pause: agents paused"), "{log}");
    assert!(log.contains("pause: agents resumed"), "{log}");
}

#[test]
fn the_command_line_pauses_and_resumes() {
    let d = Daemon::start("pause-cli", "fixture.json");
    let mut c = Client::connect(&d.sock, HelloKind::Mcp);
    let args = json!({"app": "Familiar Fixture"});
    assert!(!c.call(&tool("read"), args.clone()).1);
    let mut admin = Client::connect(&d.sock, HelloKind::Cli);
    let p = admin.request("familiar/pause", json!({}));
    assert_eq!(p["result"]["paused"], true, "{p}");
    let (text, err) = c.call(&tool("read"), args.clone());
    assert!(err && text.starts_with("Error [paused]"), "{text}");
    // An agent's session cannot resume (nor pause).
    let r = c.request("familiar/resume", json!({}));
    assert!(r.get("error").is_some(), "{r}");
    assert!(c.call(&tool("read"), args.clone()).1);
    // The person's local command can: the daemon has no menu.
    let r = admin.request("familiar/resume", json!({}));
    assert_eq!(r["result"]["paused"], false, "{r}");
    assert!(!c.call(&tool("read"), args).1);
}

#[test]
fn a_socket_passed_by_systemd_is_served_and_left_in_place() {
    let (mut d, listener) = Daemon::start_activated("act", "fixture.json");
    // The test's own copy is not needed any more; the daemon holds fd 3.
    drop(listener);
    let mut c = Client::connect(&d.sock, HelloKind::Mcp);
    let (text, err) = c.call(&tool("read"), json!({"app": "Familiar Fixture"}));
    assert!(!err, "{text}");
    let mut admin = Client::connect(&d.sock, HelloKind::Cli);
    let s = admin.request("familiar/status", json!({}));
    assert_eq!(s["result"]["socket"], d.sock.to_string_lossy().as_ref());
    assert_eq!(s["result"]["responsibility"]["method"], "systemd");
    drop(admin);
    drop(c);
    assert!(
        !d.dir.join("run").join("unused.sock").exists(),
        "it did not bind a socket of its own"
    );
    d.signal(libc::SIGTERM);
    assert_eq!(d.wait_exit(), 0);
    // systemd's socket file stays, so the next connection starts the daemon.
    assert!(d.sock.exists(), "the passed socket's file must stay");
    assert!(d.log().contains("socket: passed by systemd"), "{}", d.log());
}

#[test]
fn the_settings_privacy_panel_is_refused_while_appearance_reads() {
    let d = Daemon::start("privacy", "settings-privacy.json");
    let mut c = Client::connect(&d.sock, HelloKind::Mcp);
    let (text, err) = c.call(&tool("read"), json!({"app": "Settings"}));
    assert!(err, "{text}");
    assert!(text.starts_with("Error [refused_app]"), "{text}");
    assert!(text.contains("Privacy & Security"), "{text}");
    assert!(!text.contains("Location services"), "{text}");
    drop(c);
    drop(d);

    let d = Daemon::start("appearance", "settings-appearance.json");
    let mut c = Client::connect(&d.sock, HelloKind::Mcp);
    let (text, err) = c.call(&tool("read"), json!({"app": "Settings"}));
    assert!(!err, "{text}");
    assert!(text.contains("Style"), "{text}");
}

#[test]
fn password_managers_and_the_shell_are_refused_even_with_the_list_cleared() {
    for (snap, app, kind, loose) in [
        ("keepassxc.json", "KeePassXC", "always-refused list", false),
        ("keepassxc.json", "KeePassXC", "always-refused list", true),
        (
            "gnome-shell.json",
            "gnome-shell",
            "always refused to agents",
            true,
        ),
    ] {
        let dir = scratch("refused");
        if loose {
            loosest_settings(&dir);
        }
        let d = Daemon::start_in(dir, snap);
        if loose {
            assert!(d.log().contains("settings: read"), "{}", d.log());
        }
        let mut c = Client::connect(&d.sock, HelloKind::Mcp);
        for (t, args) in [
            ("read", json!({"app": app})),
            ("find", json!({"app": app, "query": "a"})),
        ] {
            let (text, err) = c.call(&tool(t), args);
            assert!(
                err && text.starts_with("Error [refused_app]"),
                "{snap} {t}: {text}"
            );
            assert!(text.contains(kind), "{snap} {t}: {text}");
            assert!(
                !text.contains("bank login") && !text.contains("Authenticate"),
                "{text}"
            );
        }
    }
}

/// The loosest settings a file can hold: nothing refused by the list,
/// automatic approval, take-over allowed, typed text kept in the audit. The
/// confirmed baseline is written too, so nothing is held (a scratch HOME is
/// not sealed).
fn loosest_settings(dir: &Path) {
    let cfg = dir.join("home/.config/familiar");
    let s = json!({
        "version": 1,
        "approval": "automatic",
        "takeover": "allowed",
        "refused": {"apps": [], "settings_panes": []},
        "audit_retention_days": 7,
        "audit_lengths_only": false,
        "activation": "allow",
        "user_idle_ms": 0
    });
    for sub in ["linux-dev", "mac-dev"] {
        let d = cfg.join(sub);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("settings.json"), s.to_string()).unwrap();
        std::fs::write(d.join("settings.confirmed.json"), s.to_string()).unwrap();
    }
}

#[test]
fn a_password_field_never_shows_or_takes_text_under_any_setting() {
    for loose in [false, true] {
        let dir = scratch(if loose { "pw-loose" } else { "pw-default" });
        if loose {
            loosest_settings(&dir);
        }
        let d = Daemon::start_in(dir, "fixture.json");
        if loose {
            // Applied, not held for confirmation.
            assert!(d.log().contains("settings: read"), "{}", d.log());
        }
        let mut c = Client::connect(&d.sock, HelloKind::Mcp);
        let app = json!({"app": "Familiar Fixture"});
        let mut seen = Vec::new();
        seen.push(c.call(&tool("read"), app.clone()));
        seen.push(c.call(&tool("context"), json!({})));
        seen.push(c.call(
            &tool("find"),
            json!({"app": "Familiar Fixture", "query": "Password"}),
        ));
        seen.push(c.call(
            &tool("find"),
            json!({"app": "Familiar Fixture", "query": "hunter2"}),
        ));
        for (text, _) in &seen {
            assert!(!text.contains("hunter2-secret"), "loose={loose}: {text}");
        }
        let read = &seen[0].0;
        assert!(read.contains("Password"), "the field is listed: {read}");
        // Typing into it is refused, whatever the settings say.
        let r = read
            .lines()
            .find(|l| l.contains("Password"))
            .and_then(|l| {
                let (_, rest) = l.split_once('[')?;
                let (r, _) = rest.split_once(']')?;
                Some(r.to_string())
            })
            .unwrap_or_else(|| panic!("no ref on the password line: {read}"));
        let (text, err) = c.call(&tool("set_value"), json!({"ref": r, "value": "typed"}));
        assert!(
            err && text.starts_with("Error [refused_field]"),
            "loose={loose}: {text}"
        );
        // And the audit never holds the field's text either.
        drop(c);
        let audits = d.dir.join("home/.config/familiar/audits");
        for e in std::fs::read_dir(&audits).unwrap().flatten() {
            for f in std::fs::read_dir(e.path()).unwrap().flatten() {
                let body = std::fs::read_to_string(f.path()).unwrap_or_default();
                assert!(!body.contains("hunter2-secret"), "{}", f.path().display());
                assert!(!body.contains("\"typed\""), "{}", f.path().display());
            }
        }
    }
}
