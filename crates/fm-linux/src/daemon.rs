//! Startup and the main loop (the Linux twin of fm-app's `app.rs`): signals,
//! the systemd socket, settings and audit, the backend, the server threads,
//! then the main thread waits for signals. No window, no tray, no run loop.

use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use fm_core::applog::Logger;
use fm_core::audit::{AuditLog, prune};
use fm_core::sessions::SessionTable;
use fm_core::settings::{Loaded, PollOutcome, Seal, SettingsStore};
use fm_core::socket::{self, BindError};
use fm_core::state::{AppState, DRAIN_LIMIT, GrantsProbe, LaunchInfo, UiEvent};
use fm_proto::handler::Refusals;
use fm_proto::os::Os;
use fm_proto::paths::{Env, Variant};
use fm_proto::ui::ResponsibilityState;

use crate::backend;
use crate::listen;
use crate::options::{Options, USAGE};
use crate::policy::DaemonPolicy;
use crate::policy_linux::LinuxRefusals;
use crate::signals::{Sig, Signals, classify};
use crate::sink::{BusGrants, DesktopNotifier, NotifySink};

/// Exit codes (the Mac app's).
pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 64;
pub const EXIT_IN_USE: i32 = 3;
pub const EXIT_SOCKET: i32 = 4;

/// `fm_sec::seal::NO_SECRET_STORE` on Linux (the same number on every system).
const NO_SECRET_STORE: i32 = -4;

/// Where the listener came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketSource {
    /// systemd passed it (socket activation): the socket file is systemd's
    /// and stays when the daemon stops.
    Systemd,
    /// The daemon bound it (dev): it removes the file when it stops.
    Bound,
}

/// Runs the daemon; returns the process exit code. `args` excludes the
/// program name.
pub fn run(args: &[String]) -> i32 {
    let fake_backend = match Options::parse(args) {
        Ok(Options::Version) => {
            println!(
                "{} {} (commit {})",
                Os::Linux.app_executable(),
                fm_proto::VERSION,
                fm_proto::GIT_COMMIT.unwrap_or("unknown")
            );
            return EXIT_OK;
        }
        Ok(Options::Help) => {
            println!("{USAGE}");
            return EXIT_OK;
        }
        Ok(Options::Run { fake_backend }) => fake_backend,
        Err(e) => {
            eprintln!("{}: {e}\n{USAGE}", Os::Linux.app_executable());
            return EXIT_USAGE;
        }
    };

    // Before any thread: the systemd socket (it clears LISTEN_* from the
    // environment) and the signal handlers.
    // SAFETY: no other thread exists yet.
    let passed = unsafe { listen::from_process() };
    let signals = match Signals::install() {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "{}: cannot install signal handlers: {e}",
                Os::Linux.app_executable()
            );
            return EXIT_USAGE;
        }
    };

    let signing = fm_sec::own_signing();
    let variant = Variant::from_identifier(signing.as_ref().map(|s| s.identifier.as_str()));
    let env = Env::from_process();
    let log = Arc::new(Logger::new(&env.logs_dir(variant)));
    log.log(&format!(
        "startup: {} {} (commit {}), variant {}, installed {}, args {:?}",
        variant.app_name_on(Os::Linux),
        fm_proto::VERSION,
        fm_proto::GIT_COMMIT.unwrap_or("unknown"),
        variant.as_str(),
        if signing.is_some() { "yes" } else { "no" },
        args
    ));
    let passed = match passed {
        Ok(p) => p,
        Err(e) => {
            log.log(&format!("socket: the passed socket is unusable: {e}"));
            return EXIT_SOCKET;
        }
    };

    // Settings and audit. Linux has no sealing secret (fm_sec::seal): in
    // the real home the defaults are the confirmed baseline, so a loosening
    // edit is held; a scratch HOME or the fake backend (tests) takes the
    // baseline as it is. The keychain is never asked (on the Mac this
    // binary is a test build and must not touch it).
    let real_home = fm_proto::paths::home_from_passwd().is_some_and(|h| h == env.home);
    let seal = if fake_backend.is_none() && real_home {
        Seal::Unavailable(NO_SECRET_STORE)
    } else {
        Seal::None
    };
    let (settings, loaded) = SettingsStore::open_sealed(env.settings_path(variant), seal);
    match settings.seal() {
        Seal::Unavailable(_) => {
            log.log("settings: no sealing secret on Linux; the defaults are the confirmed baseline")
        }
        Seal::Key(_) => log.log("settings: baseline sealed"),
        Seal::None => log.log("settings: baseline not sealed (test run)"),
    }
    let settings = Arc::new(settings);
    match &loaded {
        Loaded::Created => log.log(&format!(
            "settings: first launch, defaults written to {}",
            settings.path().display()
        )),
        Loaded::Restored => log.log(&format!(
            "settings: {} was missing; written back from the confirmed settings",
            settings.path().display()
        )),
        Loaded::Read => log.log(&format!("settings: read {}", settings.path().display())),
        Loaded::ReadHeld(r) => log.log(&format!(
            "settings: {} is looser than the confirmed settings; held: {}",
            settings.path().display(),
            r.join("; ")
        )),
        Loaded::Invalid(e) => log.log(&format!(
            "settings: invalid file left alone, defaults in use: {e}"
        )),
    }
    let retention = settings.effective().retention_days();
    match prune(&env.audit_root(), SystemTime::now(), retention) {
        Ok(p) if !p.sessions.is_empty() => log.log(&format!(
            "audit: pruned {} session(s) older than {retention} days",
            p.sessions.len()
        )),
        Ok(_) => {}
        Err(e) => log.log(&format!("audit: prune failed: {e}")),
    }

    // The backend, with the Linux refused table in front of the settings.
    if fake_backend.is_some() && !backend::fake_allowed(variant) {
        log.log("startup: --fake-backend is refused in the installed daemon");
        return EXIT_USAGE;
    }
    let refusals: Arc<dyn Refusals> = Arc::new(LinuxRefusals::new(settings.clone()));
    let be = match &fake_backend {
        Some(p) => match backend::fake(p, refusals.clone(), Some(backend::ref_file(&env, variant)))
        {
            Ok(b) => b,
            Err(e) => {
                log.log(&format!("startup: --fake-backend: {e}"));
                return EXIT_USAGE;
            }
        },
        None => backend::live(
            refusals.clone(),
            Some(backend::ref_file(&env, variant)),
            Arc::new(DaemonPolicy::strict(Some(log.clone()))),
        ),
    };
    log.log(&format!("startup: backend {}", be.kind.as_str()));
    let grants: Arc<dyn GrantsProbe> = Arc::new(BusGrants(be.engine.clone()));
    let sink = NotifySink::new(Arc::new(DesktopNotifier {
        app_name: variant.app_name_on(Os::Linux),
    }));

    // The socket: systemd's, else our own.
    let socket_path = env.socket_path(variant);
    let (listener, source, socket_path) = match passed {
        Some(l) => {
            let p = listen::bound_path(&l).unwrap_or(socket_path);
            log.log(&format!("socket: passed by systemd ({})", p.display()));
            (l, SocketSource::Systemd, p)
        }
        None => match bind(&socket_path, &log) {
            Ok(l) => (l, SocketSource::Bound, socket_path),
            Err(code) => return code,
        },
    };

    // The browser extension's bridge (M5), found the same way as on the
    // Mac; nothing connects to it until a familiar.<tool> step or a
    // familiar/browser/* call needs it.
    let bridge = Arc::new(fm_core::bridge::Bridge::new(
        fm_proto::bridge::BridgeEnv::from_process(&env.home, &env.user_temp),
    ));
    let state = Arc::new(AppState {
        variant,
        socket_path: socket_path.clone(),
        owns_socket: source == SocketSource::Bound,
        audit: AuditLog::new(env.audit_root()),
        env,
        launch: LaunchInfo {
            responsibility: ResponsibilityState {
                ok: true,
                method: match source {
                    SocketSource::Systemd => "systemd".to_string(),
                    SocketSource::Bound => "direct".to_string(),
                },
                pid: std::process::id() as i32,
                responsible_pid: None,
            },
            launched_wrongly: false,
            relaunched: false,
        },
        backend: be.kind,
        signer: None,
        paused: AtomicBool::new(false),
        stop_key_unavailable: AtomicBool::new(false),
        accepting: AtomicBool::new(true),
        listening: AtomicBool::new(false),
        quitting: AtomicBool::new(false),
        in_flight: AtomicUsize::new(0),
        sessions: SessionTable::new(),
        refusals,
        settings,
        engine: be.engine,
        grants,
        resolver: be.resolver,
        bridge,
        ui: sink.clone(),
        log: log.clone(),
        recent: Mutex::new(None),
        on_quit: Box::new(|| std::process::exit(EXIT_OK)),
    });
    sink.attach(&state);

    fm_core::server::start_accepting(state.clone(), listener);
    start_reaper(state.clone());
    start_settings_poll(state.clone());
    if let Loaded::ReadHeld(_) = loaded {
        state.ui.send(UiEvent::SettingsChanged);
    }
    if fake_backend.is_none() {
        let (st, sink) = (state.clone(), sink.clone());
        std::thread::spawn(move || {
            if !st.engine.ax_trusted() {
                st.log
                    .log("startup: the accessibility bus does not answer yet");
                sink.no_bus();
            }
        });
    }
    log.log("startup: ready");

    loop {
        let n = match signals.next() {
            Ok(n) => n,
            Err(e) => {
                log.log(&format!("signals: {e}; stopping"));
                stop(&state, source);
                return EXIT_OK;
            }
        };
        match classify(n) {
            Sig::TogglePause => {
                log.log(&format!("signal {n}: switching pause"));
                state.set_paused(!state.is_paused());
            }
            Sig::Stop => {
                log.log(&format!("signal {n}: stopping"));
                stop(&state, source);
                return EXIT_OK;
            }
            Sig::Ignore => log.log(&format!("signal {n}: ignored")),
        }
    }
}

fn bind(path: &Path, log: &Logger) -> Result<UnixListener, i32> {
    match socket::bind(path) {
        Ok((l, left)) => {
            log.log(&format!(
                "socket: listening on {} ({left:?} leftover)",
                path.display()
            ));
            Ok(l)
        }
        Err(BindError::InUse) => {
            log.log(&format!(
                "socket: another instance answers on {}; exiting",
                path.display()
            ));
            Err(EXIT_IN_USE)
        }
        Err(e) => {
            log.log(&format!("socket: cannot bind {}: {e}", path.display()));
            Err(EXIT_SOCKET)
        }
    }
}

/// Stops accepting, waits up to [`DRAIN_LIMIT`] for calls in flight, ends
/// the sessions in the audit, and removes the socket file when the daemon
/// bound it (systemd's stays, so the next connection starts the daemon).
pub fn stop(state: &Arc<AppState>, source: SocketSource) {
    state.accepting.store(false, Ordering::SeqCst);
    let deadline = Instant::now() + DRAIN_LIMIT;
    while state.in_flight.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    for id in state.sessions.ids() {
        let _ = state.audit.end_session(&id, fm_proto::audit::now_rfc3339());
    }
    if source == SocketSource::Bound {
        socket::remove_socket(&state.socket_path);
    }
    state.log.log(&format!(
        "stop: {} call(s) left in flight, exiting",
        state.in_flight.load(Ordering::SeqCst)
    ));
}

fn start_reaper(state: Arc<AppState>) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(15));
            state.reap_sessions(Instant::now());
        }
    });
}

fn start_settings_poll(state: Arc<AppState>) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1));
            match state.settings.poll() {
                PollOutcome::Unchanged => {}
                PollOutcome::Applied => {
                    state
                        .log
                        .log("settings: change on disk applied (not loosening)");
                    state.ui.send(UiEvent::SettingsChanged);
                }
                PollOutcome::Held(r) => {
                    state.log.log(&format!(
                        "settings: loosening change on disk held for confirmation: {}",
                        r.join("; ")
                    ));
                    state.ui.send(UiEvent::SettingsChanged);
                }
                PollOutcome::Invalid(e) => state.log.log(&format!("settings: ignored: {e}")),
            }
        }
    });
}
