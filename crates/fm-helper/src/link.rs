//! The helper's side of the socket (DESIGN 4.1 to 4.4): which socket and app
//! to talk to, the hello, the check that the server end really is the app,
//! and starting the app once by path when nothing answers.

use std::io::{self, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::os::{Os, PRODUCT};
#[cfg(not(target_os = "linux"))]
use fm_proto::paths::{self, Variant};
use fm_proto::wire::{Frame, Hello, HelloAck, HelloKind, PROTO, read_line, write_line};
use serde_json::Value;

/// Environment variables passed to the app in every hello.
pub const HELLO_ENV: &[&str] = &[
    "FAMILIAR_SESSION",
    "FAMILIAR_SESSION_NAME",
    "FAMILIAR_MAC_TOOLS",
    "FAMILIAR_MAC_HIDE_TOOLS",
];

/// How long a call waits for the app to answer after starting it, in
/// milliseconds (default 10000). Tests shorten it.
pub const START_WAIT_ENV: &str = "FAMILIAR_MAC_START_WAIT_MS";

/// How long to wait for the app's answer to the hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// How often to try the socket while waiting for the app.
const POLL: Duration = Duration::from_millis(100);

/// Where the app is and how to reach it.
#[derive(Debug, Clone)]
pub struct Target {
    pub socket: PathBuf,
    /// The signing identifier the server end must have.
    pub app_id: String,
    /// The app bundle this helper sits in, which it may start; `None` when
    /// the helper does not run from `<bundle>/Contents/Helpers/`.
    pub bundle: Option<PathBuf>,
    pub start_wait: Duration,
}

impl Target {
    /// From this process: its own signing identifier decides the variant and
    /// the app id; the socket follows `FAMILIAR_MAC_SOCK` or the confstr folder.
    /// On Linux there is no signature: the installed layout decides
    /// (`crate::link_linux`).
    pub fn from_process() -> Target {
        #[cfg(target_os = "linux")]
        {
            crate::link_linux::target_from_process()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Target::from_signature()
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn from_signature() -> Target {
        let own = fm_sec::own_signing();
        let own_id = own.as_ref().map(|s| s.identifier.as_str());
        let variant = Variant::from_identifier(own_id);
        let app_id = own_id
            .and_then(Variant::app_id_for_helper)
            .unwrap_or(variant.bundle_id())
            .to_string();
        let bundle = std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .and_then(|p| paths::bundle_of_helper(&p));
        Target {
            socket: paths::socket_path(variant),
            app_id,
            bundle,
            start_wait: start_wait_from_env(),
        }
    }
}

/// [`START_WAIT_ENV`] in milliseconds, else 10 s.
pub(crate) fn start_wait_from_env() -> Duration {
    std::env::var(START_WAIT_ENV)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(10))
}

/// Builds the hello for this process.
pub fn hello(kind: HelloKind, initialize: Value) -> Hello {
    let env = HELLO_ENV
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "/".to_string());
    Hello {
        proto: PROTO,
        kind,
        helper_version: fm_proto::VERSION.to_string(),
        initialize,
        env,
        cwd,
    }
}

/// An admitted connection: write lines to `writer`, read them from `reader`.
pub struct Connected {
    pub writer: UnixStream,
    pub reader: BufReader<UnixStream>,
    pub ack: HelloAck,
}

/// Why no session was opened.
#[derive(Debug)]
pub enum LinkError {
    /// Nothing answered on the socket (after the wait, when there was one).
    NotRunning { socket: PathBuf, detail: String },
    /// The app answered the hello with an error (`app_updated`, `launch_error`, ...).
    Refused(ToolError),
    /// Something else is on the socket.
    WrongPeer { socket: PathBuf, why: String },
}

impl LinkError {
    /// The error as the agent sees it.
    pub fn to_tool_error(&self, target: &Target, waited: bool) -> ToolError {
        match self {
            LinkError::NotRunning { socket, detail } => {
                let mut msg = if waited {
                    format!(
                        "nothing answered on {} within {} ({detail})",
                        socket.display(),
                        fm_proto::results::seconds(target.start_wait)
                    )
                } else {
                    format!("nothing answers on {} ({detail})", socket.display())
                };
                if waited && target.bundle.is_none() {
                    msg.push_str(cannot_start_on(Os::CURRENT));
                }
                ToolError::new(
                    ErrorCode::AppNotRunning,
                    format!("{PRODUCT} is not running: {msg}."),
                )
            }
            LinkError::Refused(e) => e.clone(),
            LinkError::WrongPeer { socket, why } => ToolError::new(
                ErrorCode::AppNotRunning,
                format!(
                    "the program on {} is not {PRODUCT} ({why}), so this helper will not talk to it.",
                    socket.display()
                ),
            ),
        }
    }
}

/// Why a helper that waited could not start the app itself: on the Mac it
/// is not inside the app bundle; on Linux it is not the installed helper,
/// the one that may start the socket unit.
pub fn cannot_start_on(os: Os) -> &'static str {
    match os {
        Os::Mac => "; this helper is not inside the app bundle, so it cannot start the app",
        Os::Linux => {
            "; this helper is not the installed familiar-desktop, so it cannot start the daemon"
        }
    }
}

fn not_running(target: &Target, detail: impl Into<String>) -> LinkError {
    LinkError::NotRunning {
        socket: target.socket.clone(),
        detail: detail.into(),
    }
}

/// One attempt: connect, check the peer, send the hello, read the answer.
///
/// On the Mac the peer is checked before the hello. On Linux the client
/// side of a socket-activated socket names systemd, which called
/// `listen()`, so only the uid is checked before the hello, and the daemon
/// is checked by the credentials the kernel attaches to its answer, before
/// a byte of it is read.
pub fn connect_once(target: &Target, hello: &Hello) -> Result<Connected, LinkError> {
    let wrong_peer = |e: fm_sec::PeerError| LinkError::WrongPeer {
        socket: target.socket.clone(),
        why: e.to_string(),
    };
    #[cfg(not(target_os = "linux"))]
    let mut stream = {
        let s =
            UnixStream::connect(&target.socket).map_err(|e| not_running(target, e.to_string()))?;
        fm_sec::check_peer(s.as_raw_fd(), &target.app_id).map_err(wrong_peer)?;
        s
    };
    #[cfg(target_os = "linux")]
    let mut stream = {
        let s = fm_sec::connect_for_sender_check(&target.socket)
            .map_err(|e| not_running(target, e.to_string()))?;
        fm_sec::check_peer_uid(s.as_raw_fd()).map_err(wrong_peer)?;
        s
    };
    let io_err = |e: io::Error| not_running(target, format!("hello failed: {e}"));
    stream
        .set_read_timeout(Some(HELLO_TIMEOUT))
        .map_err(io_err)?;
    stream
        .set_write_timeout(Some(HELLO_TIMEOUT))
        .map_err(io_err)?;
    write_line(&mut stream, &Frame::Hello(hello.clone()).to_line()).map_err(io_err)?;
    #[cfg(target_os = "linux")]
    match fm_sec::check_sender(stream.as_raw_fd(), &target.app_id) {
        Ok(_) => {}
        Err(fm_sec::PeerError::Io(e)) => {
            return Err(match e.kind() {
                io::ErrorKind::UnexpectedEof => {
                    not_running(target, "the app closed the connection before answering")
                }
                io::ErrorKind::InvalidData => wrong_peer(fm_sec::PeerError::Io(e)),
                _ => io_err(e),
            });
        }
        Err(e) => return Err(wrong_peer(e)),
    }
    let mut reader = BufReader::new(stream.try_clone().map_err(io_err)?);
    let line = read_line(&mut reader)
        .map_err(io_err)?
        .ok_or_else(|| not_running(target, "the app closed the connection before answering"))?;
    let ack = match Frame::parse(&line) {
        Ok(Frame::HelloAck(a)) => a,
        Ok(Frame::HelloError(e)) => {
            return Err(LinkError::Refused(ToolError::new(e.code, e.message)));
        }
        Ok(Frame::Hello(_)) | Err(_) => {
            return Err(LinkError::WrongPeer {
                socket: target.socket.clone(),
                why: "it did not answer the hello".into(),
            });
        }
    };
    stream.set_read_timeout(None).map_err(io_err)?;
    stream.set_write_timeout(None).map_err(io_err)?;
    reader.get_ref().set_read_timeout(None).map_err(io_err)?;
    Ok(Connected {
        writer: stream,
        reader,
        ack,
    })
}

#[cfg(target_os = "linux")]
use crate::link_linux::launch;

/// Connects; when nothing answers and `start` is set, starts the app once by
/// path (only from inside a bundle) and keeps trying for `start_wait`.
pub fn connect(target: &Target, hello: &Hello, start: bool) -> Result<Connected, LinkError> {
    match connect_once(target, hello) {
        Err(LinkError::NotRunning { .. }) if start => {}
        other => return other,
    }
    launch(target);
    let deadline = Instant::now() + target.start_wait;
    loop {
        std::thread::sleep(POLL);
        match connect_once(target, hello) {
            Err(e @ LinkError::NotRunning { .. }) => {
                if Instant::now() >= deadline {
                    return Err(e);
                }
            }
            other => return other,
        }
    }
}

/// `open -g -j -a <bundle>`: LaunchServices starts the app in the
/// background, hidden, responsible for itself (DESIGN 1, 3.2). On Linux,
/// systemd socket activation starts the daemon (`crate::link_linux`).
#[cfg(target_os = "macos")]
fn launch(target: &Target) {
    let Some(bundle) = &target.bundle else {
        return;
    };
    let r = Command::new("/usr/bin/open")
        .args(["-g", "-j", "-a"])
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(e) = r {
        eprintln!("familiar-mac: cannot start {}: {e}", bundle.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_proto::paths::Variant;

    #[test]
    fn hello_carries_the_selected_env_and_cwd() {
        let h = hello(HelloKind::Cli, serde_json::json!({"a": 1}));
        assert_eq!(h.kind, HelloKind::Cli);
        assert_eq!(h.helper_version, fm_proto::VERSION);
        assert_eq!(h.initialize["a"], 1);
        assert!(h.env.keys().all(|k| HELLO_ENV.contains(&k.as_str())));
        assert_eq!(
            h.cwd,
            std::env::current_dir().unwrap().display().to_string()
        );
    }

    #[test]
    fn a_test_binary_is_not_in_a_bundle_and_talks_to_the_dev_app() {
        let t = Target::from_process();
        assert!(t.bundle.is_none());
        assert_eq!(t.app_id, Variant::Dev.bundle_id());
    }

    #[test]
    fn the_link_text_names_the_product_of_each_system() {
        assert!(cannot_start_on(Os::Mac).contains("app bundle"));
        let l = cannot_start_on(Os::Linux);
        assert!(
            l.contains("installed familiar-desktop") && l.contains("daemon"),
            "{l}"
        );
        assert!(!l.contains("bundle"), "{l}");
        let t = Target {
            socket: "/run/user/1000/familiar/desktop.sock".into(),
            app_id: "x".into(),
            bundle: None,
            start_wait: Duration::from_secs(1),
        };
        let r = LinkError::WrongPeer {
            socket: t.socket.clone(),
            why: "w".into(),
        }
        .to_tool_error(&t, false)
        .render();
        assert!(r.contains(&format!("is not {PRODUCT} (w)")), "{r}");
    }

    #[test]
    fn not_running_names_the_socket_and_why_it_cannot_start() {
        let t = Target {
            socket: "/nonexistent/mac.sock".into(),
            app_id: "x".into(),
            bundle: None,
            start_wait: Duration::from_millis(1500),
        };
        let e = connect(&t, &hello(HelloKind::Cli, Value::Null), false)
            .err()
            .unwrap();
        let r = e.to_tool_error(&t, true).render();
        assert!(
            r.starts_with(&format!("Error [app_not_running]: {PRODUCT} is not running: nothing answered on /nonexistent/mac.sock within 1.5 s")),
            "{r}"
        );
        assert!(r.contains(cannot_start_on(Os::CURRENT)), "{r}");
        assert!(r.contains("\nNext step: "), "{r}");
    }
}
