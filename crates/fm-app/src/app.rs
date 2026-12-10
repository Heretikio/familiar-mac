//! Startup (DESIGN 3.2, 4, 19.2): the responsibility check and relaunch,
//! settings, audit pruning, the backend, the socket, the worker threads, the
//! menu bar item, the stop key and onboarding, then the AppKit run loop.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant, SystemTime};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use fm_proto::handler::Refusals;
use fm_proto::paths::{Env, Variant};
use fm_proto::ui::GrantsState;

use crate::applog::Logger;
use crate::audit::{AuditLog, prune};
use crate::backend;
use crate::responsibility::{Decision, RELAUNCH_MARKER, decide, probe_self};
use crate::sessions::SessionTable;
use crate::settings::{Loaded, PollOutcome, SettingsStore};
use crate::socket::{self, BindError};
use crate::state::{AppState, FixedGrants, GrantsProbe, LaunchInfo, UiEvent};
use crate::ui;

/// Exit codes.
pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 64;
pub const EXIT_IN_USE: i32 = 3;
pub const EXIT_SOCKET: i32 = 4;

/// Skip the onboarding window on first launch (tests).
pub const NO_ONBOARDING_ENV: &str = "FAMILIAR_MAC_NO_ONBOARDING";
/// Show the onboarding window at every launch (tests).
pub const SHOW_ONBOARDING_ENV: &str = "FAMILIAR_MAC_SHOW_ONBOARDING";

/// Command-line options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Options {
    pub fake_backend: Option<PathBuf>,
    pub relaunched: bool,
    pub unknown: Vec<String>,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Options, String> {
        let mut o = Options::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--fake-backend" => {
                    let p = it.next().ok_or("--fake-backend needs a snapshot path")?;
                    o.fake_backend = Some(PathBuf::from(p));
                }
                RELAUNCH_MARKER => o.relaunched = true,
                other => o.unknown.push(other.to_string()),
            }
        }
        Ok(o)
    }

    /// The arguments a relaunched instance gets: the same ones plus the marker.
    pub fn relaunch_args(args: &[String]) -> Vec<String> {
        let mut v: Vec<String> = args
            .iter()
            .filter(|a| a.as_str() != RELAUNCH_MARKER)
            .cloned()
            .collect();
        v.push(RELAUNCH_MARKER.to_string());
        v
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1")
}

/// The web folder: `Contents/Resources/web` in a bundle, else the crate's
/// `web/` folder for a `cargo run` build.
fn web_dir() -> Option<PathBuf> {
    if let Some(r) = ui::relaunch::resources_dir() {
        let d = r.join("web");
        return d.is_dir().then_some(d);
    }
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    d.is_dir().then_some(d)
}

/// Runs the app; returns the process exit code.
pub fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match Options::parse(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("familiar-mac-app: {e}");
            return EXIT_USAGE;
        }
    };
    let signing = fm_sec::own_signing();
    let variant = Variant::from_identifier(signing.as_ref().map(|s| s.identifier.as_str()));
    // The installed app never follows HOME from its environment (see
    // Env::for_app); test runs (dev variant, fake backend) do.
    let trust_home = variant == Variant::Dev || opts.fake_backend.is_some();
    let env = Env::for_app(trust_home);
    let log = Arc::new(Logger::new(&env.logs_dir(variant)));
    if !trust_home
        && let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty())
        && std::path::Path::new(&h) != env.home
    {
        log.log(&format!(
            "startup: HOME is {:?} but the app uses the account's home {} (HOME is followed only by the dev variant and with a fake backend)",
            h,
            env.home.display()
        ));
    }
    log.log(&format!(
        "startup: {} {} (commit {}), variant {}, signed {}, args {:?}",
        variant.app_name(),
        fm_proto::VERSION,
        fm_proto::GIT_COMMIT.unwrap_or("unknown"),
        variant.as_str(),
        if signing.is_some() { "yes" } else { "no" },
        args
    ));

    // 1. Who is this process charged to? (DESIGN 3.2)
    let probe = probe_self();
    let (decision, resp) = decide(&probe, opts.relaunched);
    log.log(&format!(
        "startup: responsibility ok={} method={} pid={} responsible_pid={} ppid={} relaunched={} decision={:?}",
        resp.ok,
        resp.method,
        resp.pid,
        resp.responsible_pid.map(|p| p.to_string()).unwrap_or_else(|| "none".into()),
        probe.ppid,
        opts.relaunched,
        decision
    ));
    if decision == Decision::Relaunch {
        // No AX, no socket: start a new instance through LaunchServices and exit.
        match ui::relaunch::own_bundle() {
            Some(bundle) => {
                let new_args = Options::relaunch_args(&args);
                match ui::relaunch::open_new_instance(
                    &bundle,
                    &new_args,
                    &ui::relaunch::passed_env(),
                    Duration::from_secs(15),
                ) {
                    Ok(pid) => {
                        log.log(&format!(
                            "relaunch: started a new instance (pid {pid}); this instance exits without binding the socket"
                        ));
                        return EXIT_OK;
                    }
                    Err(e) => log.log(&format!(
                        "relaunch: failed: {e}; staying up as launched wrongly"
                    )),
                }
            }
            None => {
                log.log("relaunch: not running from an app bundle; staying up as launched wrongly")
            }
        }
    }
    let launched_wrongly = decision != Decision::Proceed;

    let Some(mtm) = MainThreadMarker::new() else {
        log.log("startup: not on the main thread");
        return EXIT_USAGE;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    // 2. Settings and audit.
    // The confirmed baseline is sealed with a keychain secret only in the
    // real app under the user's own home: never with the fake backend or a
    // scratch HOME (tests), which must not touch the login keychain.
    let real_home = fm_proto::paths::home_from_passwd().is_some_and(|h| h == env.home);
    let (seal, expected) = if opts.fake_backend.is_none() && !launched_wrongly && real_home {
        crate::settings::Seal::from_keychain(variant)
    } else {
        (
            crate::settings::Seal::None,
            crate::settings::BaselineExpected(false),
        )
    };
    let (settings, loaded) =
        SettingsStore::open_expecting(env.settings_path(variant), seal, expected);
    match settings.seal() {
        crate::settings::Seal::Key(_) => log.log("settings: baseline sealed with the keychain secret"),
        crate::settings::Seal::Unavailable(st) => log.log(&format!(
            "settings: the keychain secret could not be read (OSStatus {st}); the defaults are the confirmed baseline"
        )),
        crate::settings::Seal::None => log.log("settings: baseline not sealed (test run)"),
    }
    if settings.unsealed_baseline() {
        log.log(
            "settings: the confirmed baseline was missing or its seal did not verify; the defaults are the baseline",
        );
    }
    let settings = Arc::new(settings);
    match &loaded {
        Loaded::Created => log.log(&format!(
            "settings: first launch, defaults written to {}",
            settings.path().display()
        )),
        Loaded::Restored => log.log(&format!(
            "settings: {} was missing; written back from the last confirmed settings",
            settings.path().display()
        )),
        Loaded::Read => log.log(&format!("settings: read {}", settings.path().display())),
        Loaded::ReadHeld(r) => log.log(&format!(
            "settings: {} is looser than the last confirmed settings; held for confirmation: {}",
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
    // Screenshots saved with save_to_disk: kept 7 days (DESIGN 9.1).
    let shots = env.shots_dir(variant);
    fm_engine::screenshot::set_shots_root(shots.clone());
    match fm_engine::screenshot::prune_shots(
        &shots,
        SystemTime::now(),
        fm_engine::screenshot::SHOTS_MAX_AGE,
    ) {
        Ok(n) if n > 0 => log.log(&format!(
            "shots: removed {n} screenshot(s) older than 7 days"
        )),
        Ok(_) => {}
        Err(e) => log.log(&format!("shots: prune failed: {e}")),
    }

    // 3. The backend.
    if opts.fake_backend.is_some() && !backend::fake_allowed(variant) {
        log.log("startup: --fake-backend is refused in the installed app");
        return EXIT_USAGE;
    }
    let refusals: Arc<dyn Refusals> = settings.clone();
    // A longer pause between take-over events, for the live interrupt test
    // (dev variant only; the installed app ignores the variable).
    let gap_var = std::env::var(fm_proto::paths::TAKEOVER_GAP_ENV).ok();
    let gap = match backend::takeover_gap(variant, gap_var.as_deref()) {
        Ok(g) => {
            if let Some(g) = g {
                log.log(&format!(
                    "startup: take-over gap {} ms ({})",
                    g.as_millis(),
                    fm_proto::paths::TAKEOVER_GAP_ENV
                ));
            }
            g
        }
        Err(why) => {
            log.log(&format!("startup: {why}"));
            None
        }
    };
    let be = if launched_wrongly {
        backend::none()
    } else if let Some(p) = &opts.fake_backend {
        match backend::fake(
            p,
            refusals,
            Some(backend::ref_file(&env, variant)),
            Some(backend::pressed_file(&env, variant)),
            gap,
        ) {
            Ok(b) => b,
            Err(e) => {
                log.log(&format!("startup: --fake-backend: {e}"));
                return EXIT_USAGE;
            }
        }
    } else {
        backend::live(
            refusals,
            Some(backend::ref_file(&env, variant)),
            Some(backend::pressed_file(&env, variant)),
            gap,
        )
    };
    // Keys or buttons a take-over left down when the app last ended without
    // cleaning up (a crash) come up now (DESIGN 8.2).
    if let Some(line) = be.engine.recover_takeover() {
        log.log(&line);
    }
    let grants: Arc<dyn GrantsProbe> = if launched_wrongly {
        Arc::new(FixedGrants(None))
    } else if opts.fake_backend.is_some() {
        // The fake backend makes no AX call at all, not even the silent check.
        Arc::new(FixedGrants(Some(GrantsState {
            accessibility: be.engine.ax_trusted(),
            screen_recording: false,
        })))
    } else {
        Arc::new(ui::LiveGrants)
    };
    log.log(&format!("startup: backend {}", be.kind.as_str()));

    let socket_path = env.socket_path(variant);
    let bridge = Arc::new(crate::bridge::Bridge::new(
        fm_proto::bridge::BridgeEnv::from_process(&env.home, &env.user_temp),
    ));
    let state = Arc::new(AppState {
        variant,
        socket_path: socket_path.clone(),
        owns_socket: true,
        audit: AuditLog::new(env.audit_root()),
        env,
        launch: LaunchInfo {
            responsibility: resp,
            launched_wrongly,
            relaunched: opts.relaunched,
        },
        backend: be.kind,
        signer: signing.map(|s| s.leaf_cn),
        paused: AtomicBool::new(false),
        stop_key_unavailable: AtomicBool::new(false),
        accepting: AtomicBool::new(true),
        listening: AtomicBool::new(false),
        quitting: AtomicBool::new(false),
        in_flight: AtomicUsize::new(0),
        sessions: SessionTable::new(),
        refusals: settings.clone(),
        settings,
        engine: be.engine,
        grants,
        resolver: be.resolver,
        ui: Arc::new(ui::MainUiSink),
        log: log.clone(),
        recent: Mutex::new(None),
        on_quit: Box::new(|| std::process::exit(EXIT_OK)),
        bridge,
    });

    // 4. The socket.
    let listener = match socket::bind(&socket_path) {
        Ok((l, left)) => {
            log.log(&format!(
                "socket: listening on {} ({:?} leftover)",
                socket_path.display(),
                left
            ));
            l
        }
        Err(BindError::InUse) => {
            log.log(&format!(
                "socket: another instance answers on {}; exiting",
                socket_path.display()
            ));
            return EXIT_IN_USE;
        }
        Err(e) => {
            log.log(&format!(
                "socket: cannot bind {}: {e}",
                socket_path.display()
            ));
            return EXIT_SOCKET;
        }
    };
    // The take-over indicator, and the take-over parameters in tools/list
    // only while take-over is on in settings (DECISIONS 20).
    state
        .engine
        .set_takeover_watch(Arc::new(crate::state::TakeoverToUi(state.ui.clone())));
    state.sync_takeover_listing();
    // Approval prompts (M4) are native panels on the main thread. The asker
    // is installed before the socket accepts calls, so a call that started
    // the app never finds no way to ask; a prompt shown before the menu bar
    // item exists waits on the main queue until `ui::install` is done.
    state
        .settings
        .approvals
        .set_asker(std::sync::Arc::new(ui::approval_panel::MainAsker));
    crate::server::start_accepting(state.clone(), listener);
    start_reaper(state.clone());
    start_settings_poll(state.clone());
    ui::start_ticker(state.clone());

    // 5. The main thread: menu bar item, stop key, onboarding.
    let first_launch = loaded == Loaded::Created;
    ui::install(mtm, state.clone(), web_dir());
    let reg = crate::hotkey::register_stop_key(
        mtm,
        Box::new(|| {
            dispatch2::DispatchQueue::main().exec_async(|| ui::with_ctl(|c| c.on_stop_key()));
        }),
    );
    log.log(&format!(
        "hotkey: registered status={} handler_status={} (Control-Option-Command-period)",
        reg.hotkey_status, reg.handler_status
    ));
    if !reg.ok() {
        // Usually a second copy of Familiar for Mac (a dev build) holds the
        // key: say so in the menu and in `familiar/status` (doctor).
        log.log("hotkey: the stop key is unavailable in this copy");
        state
            .stop_key_unavailable
            .store(true, std::sync::atomic::Ordering::SeqCst);
        ui::with_ctl(|c| c.render());
    }
    // The first start from setup asks for Accessibility once (DESIGN 14.2
    // step 6): only with setup's fresh marker, never from a tool call.
    let first = crate::first_grant::take(
        &state.env.config_dir(variant),
        &crate::first_grant::StartFacts {
            variant,
            launched_wrongly,
            fake_backend: opts.fake_backend.is_some(),
            accessibility: state.grants.grants().map(|g| g.accessibility),
        },
        unix_now(),
    );
    let first = match first {
        crate::first_grant::Outcome::NoMarker => None,
        crate::first_grant::Outcome::Skipped(why) => {
            log.log(&format!("first launch: no prompt: {why}"));
            None
        }
        crate::first_grant::Outcome::Prompt(t) => Some(t),
    };
    let show = env_flag(SHOW_ONBOARDING_ENV) || (first_launch && !env_flag(NO_ONBOARDING_ENV));
    if let Some(t) = first {
        ui::with_ctl(|c| c.first_launch_prompt(t));
    } else if show {
        ui::with_ctl(|c| c.show_onboarding());
    }
    log.log("startup: ready");
    app.run();
    EXIT_OK
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn options() {
        let o = Options::parse(&s(&[
            "--fake-backend",
            "/x/snap.json",
            RELAUNCH_MARKER,
            "-NSFoo",
        ]))
        .unwrap();
        assert_eq!(o.fake_backend.as_deref(), Some(Path::new("/x/snap.json")));
        assert!(o.relaunched);
        assert_eq!(o.unknown, vec!["-NSFoo"]);
        assert!(Options::parse(&s(&["--fake-backend"])).is_err());
        assert_eq!(
            Options::relaunch_args(&s(&["--fake-backend", "a", RELAUNCH_MARKER])),
            s(&["--fake-backend", "a", RELAUNCH_MARKER])
        );
        assert_eq!(Options::relaunch_args(&[]), s(&[RELAUNCH_MARKER]));
    }

    #[test]
    fn the_crate_web_folder_has_the_page() {
        let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        assert!(d.join("onboarding.html").is_file());
    }
}
