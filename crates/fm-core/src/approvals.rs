//! Approvals and client admission (M4, DESIGN 11.2, 11.4, 11.5; DECISIONS
//! provisional "M3 and M4 build packages" 3 to 6).
//!
//! The dispatcher asks [`Approvals`] after the refusal check and before the
//! engine. In the automatic mode nothing asks. In "ask once per app" the
//! first call of any kind that touches an app asks, and "Allow for this app"
//! is remembered for the session or, with the ask-once memory setting
//! "until revoked", in `decisions.json`. In "ask every time" every acting
//! call and every screenshot asks and reads ask once per app per session.
//! In both ask modes window close, `mac_quit` and menu items titled Delete,
//! Erase, Empty Trash or Quit always ask. A batch asks once, listing its
//! steps.
//!
//! A prompt is shown by an [`AskUser`] (the app's native panel with
//! hardware-only buttons; never the web page) and answered through
//! [`Approvals::answer`]. The call waits up to 30 s, with progress
//! notifications; with no answer it returns `permission_required` and the
//! prompt stays, so a retry with the same arguments finds the answer.
//!
//! Admission ("New client programs: ask once per program"): the client
//! program is the first program above the helper in the parent chain that
//! is not a shell. An unknown program's first call waits for the panel like
//! an approval; the known programs are kept in `clients.json`. It is checked
//! at the first call rather than at the hello, because the helper waits only
//! 5 s for the hello's answer.
//!
//! `decisions.json` and `clients.json` sit next to `settings.json` and are
//! sealed with the same keychain HMAC as the confirmed settings; a file
//! whose seal does not verify counts as empty, so everything asks again
//! (never looser).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use fm_proto::approval::{
    ApprovalAnswer, ApprovalRequest, AskApp, AskKind, AskStep, AskSubject, CallClass, TakeoverGate,
};
use fm_proto::audit::{ChainStep, Decision};
use fm_proto::errors::{ErrorCode, ToolError};
use fm_proto::handler::{CallContext, ClientInfo};
use fm_proto::ids::SessionId;
use fm_proto::os::PRODUCT;
use fm_proto::policy::TargetIdentity;
use serde::{Deserialize, Serialize};

use crate::settings::{Approval, AskMemory, ClientAdmission, Seal, Settings};

/// How long a call waits for the person's answer.
pub const ASK_WAIT: Duration = Duration::from_secs(30);

/// How long an answered prompt nobody collected, or an open one nobody
/// waits for, is kept.
pub const ANSWER_KEPT: Duration = Duration::from_secs(600);

/// How often a waiting call sends a progress notification.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);

const DECISIONS_NAME: &str = "decisions.json";
const CLIENTS_NAME: &str = "clients.json";

/// Programs that start other programs and are never the client.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "tcsh", "csh", "login", "env", "nohup", "sudo",
    "script", "timeout", "xargs", "tmux", "screen",
];

/// Shows and withdraws prompts: the app's native panel.
pub trait AskUser: Send + Sync {
    /// Shows prompt `id` (returns at once).
    fn show(&self, id: u64, req: &ApprovalRequest);
    /// Prompt `id` is answered or no longer needed.
    fn close(&self, id: u64);
}

/// One call or batch step as the ask modes see it.
#[derive(Debug, Clone, PartialEq)]
pub struct StepAsk {
    pub class: CallClass,
    pub step: AskStep,
}

impl StepAsk {
    /// A step from a call's class and the app the engine named.
    pub fn new(
        tool: &str,
        class: CallClass,
        target: Option<&TargetIdentity>,
        summary: Option<&str>,
    ) -> StepAsk {
        StepAsk {
            step: AskStep {
                tool: tool.to_string(),
                kind: class.kind,
                app: target.map(AskApp::of),
                summary: summary.map(|s| crate::redact::cut(s, 120)),
                always: class.always.clone(),
                does: None,
            },
            class,
        }
    }

    fn key(&self) -> Option<&str> {
        self.step.app.as_ref().map(|a| a.key.as_str())
    }
}

/// What the approval step decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Nothing asked (automatic, or already allowed).
    Auto,
    /// The person allowed it (`asked:allowed_once` or `asked:allowed_app`).
    Allowed(Decision),
    /// Denied, or no answer in time: the error to return.
    Refused(Decision, ToolError),
}

/// An app remembered by "Allow for this app".
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RememberedApp {
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// RFC 3339.
    pub allowed_at: String,
}

/// A client program the person admitted.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct KnownClient {
    /// Signing identifier when signed, else the executable path.
    pub key: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// RFC 3339.
    pub allowed_at: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
struct DecisionsFile {
    version: u32,
    apps: Vec<RememberedApp>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
struct ClientsFile {
    version: u32,
    programs: Vec<KnownClient>,
}

/// A remembered answer in a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remembered {
    /// Allow for this app (ask-once mode).
    App,
    /// Reads of this app (ask-every-time mode: reads ask once per app per session).
    Reads,
}

struct Pending {
    id: u64,
    fingerprint: String,
    answer: Option<ApprovalAnswer>,
    since: Instant,
}

struct Inner {
    next_id: u64,
    pending: Vec<Pending>,
    session: HashMap<SessionId, HashMap<String, Remembered>>,
    decisions: DecisionsFile,
    clients: ClientsFile,
    /// Sessions whose client program was admitted.
    admitted: HashSet<SessionId>,
    /// Sessions whose client program the person denied: every later call
    /// is refused at once, without another panel.
    refused_clients: HashSet<SessionId>,
}

/// The approval state: session answers, the sealed files and open prompts.
pub struct Approvals {
    dir: PathBuf,
    seal: Seal,
    asker: RwLock<Option<Arc<dyn AskUser>>>,
    inner: Mutex<Inner>,
    cv: Condvar,
    wait: Duration,
    /// A sealed file was there but its seal did not verify at start.
    unsealed: Vec<String>,
}

/// The batch being run on this thread, and the apps its prompt allowed.
struct BatchPass {
    keys: HashSet<String>,
    decision: Decision,
}

thread_local! {
    static BATCH: RefCell<Option<BatchPass>> = const { RefCell::new(None) };
}

/// Ends the batch pass when dropped.
pub struct BatchGuard(());

impl Drop for BatchGuard {
    fn drop(&mut self) {
        BATCH.with(|b| *b.borrow_mut() = None);
    }
}

impl BatchGuard {
    /// Steps of the batch on this thread whose app is in `keys` (and steps
    /// that touch no app) are allowed with `decision` without asking again.
    pub fn enter(keys: HashSet<String>, decision: Decision) -> BatchGuard {
        BATCH.with(|b| *b.borrow_mut() = Some(BatchPass { keys, decision }));
        BatchGuard(())
    }
}

fn batch_allows(s: &StepAsk) -> Option<Decision> {
    BATCH.with(|b| {
        let b = b.borrow();
        let pass = b.as_ref()?;
        match s.key() {
            Some(k) if pass.keys.contains(k) => Some(pass.decision),
            _ if s.class.app_free => Some(Decision::Auto),
            _ => None,
        }
    })
}

/// The client program of a chain: the first step above the helper (step
/// 0) that is not a shell.
pub fn client_program(chain: &[ChainStep]) -> Option<&ChainStep> {
    chain.iter().skip(1).find(|s| {
        let base = s.path.rsplit('/').next().unwrap_or(&s.path);
        let base = base.trim_start_matches('-');
        !SHELLS.contains(&base)
    })
}

/// What admission remembers a program by.
pub fn program_key(step: &ChainStep) -> String {
    match &step.identifier {
        Some(id) if !id.is_empty() => format!("id:{id}"),
        _ => format!("path:{}", step.path),
    }
}

/// A program for the prompt: `claude (/opt/homebrew/bin/claude)`.
fn program_words(step: &ChainStep) -> String {
    let base = step.path.rsplit('/').next().unwrap_or(&step.path);
    match &step.identifier {
        Some(id) => format!("{base} ({}, signed as {id})", step.path),
        None => format!("{base} ({})", step.path),
    }
}

fn denied_error(what: &str) -> ToolError {
    ToolError::new(
        ErrorCode::Denied,
        format!("the user denied {what} in {PRODUCT}'s prompt."),
    )
    .with_details(
        "Do not repeat the same step. Ask the user what to do instead, or take another way.",
    )
}

/// The person denied the client program: Familiar's tools are off for the
/// whole session (later calls get this at once, with no new panel).
fn admission_denied_error() -> ToolError {
    ToolError::new(
        ErrorCode::Denied,
        format!(
            "the user denied this agent program the use of {PRODUCT} in its prompt, so its tools are off for this session."
        ),
    )
    .with_details(format!(
        "Do not call {PRODUCT}'s tools again in this session (each would be refused the same way). Tell the user if the task needs them; they can start a new session after allowing the program."
    ))
}

/// No prompt could be shown at all (the app's prompt UI is not installed:
/// a start still in progress, or a build without prompts). Never says a
/// prompt is open.
fn no_prompt_error(what: &str) -> ToolError {
    ToolError::new(
        ErrorCode::Internal,
        format!(
            "{PRODUCT} has no prompt to ask the user to allow {what} with (its prompt window is not installed), so nothing was done and no prompt is open."
        ),
    )
}

fn waiting_error(what: &str) -> ToolError {
    ToolError::new(
        ErrorCode::PermissionRequired,
        format!(
            "{PRODUCT} is asking the user to allow {what}, and no answer came within {} s. Its prompt stays open.",
            ASK_WAIT.as_secs()
        ),
    )
    .with_details(format!(
        "Tell the user a prompt from {PRODUCT} is waiting, then call again with the same arguments: the answer is kept for {} minutes.",
        ANSWER_KEPT.as_secs() / 60
    ))
}

impl Approvals {
    /// Loads the sealed files next to `settings_path`.
    pub fn open(settings_path: &Path, seal: Seal) -> Approvals {
        Approvals::with_wait(settings_path, seal, ASK_WAIT)
    }

    /// [`Approvals::open`] with another wait (tests).
    pub fn with_wait(settings_path: &Path, seal: Seal, wait: Duration) -> Approvals {
        let dir = settings_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let mut unsealed = Vec::new();
        let (decisions, bad) = read_sealed::<DecisionsFile>(&dir.join(DECISIONS_NAME), &seal);
        if bad {
            unsealed.push(DECISIONS_NAME.to_string());
        }
        let (clients, bad) = read_sealed::<ClientsFile>(&dir.join(CLIENTS_NAME), &seal);
        if bad {
            unsealed.push(CLIENTS_NAME.to_string());
        }
        Approvals {
            dir,
            seal,
            asker: RwLock::new(None),
            inner: Mutex::new(Inner {
                next_id: 1,
                pending: Vec::new(),
                session: HashMap::new(),
                decisions: decisions.unwrap_or_default(),
                clients: clients.unwrap_or_default(),
                admitted: HashSet::new(),
                refused_clients: HashSet::new(),
            }),
            cv: Condvar::new(),
            wait,
            unsealed,
        }
    }

    /// The sealed files that were there at start but did not verify (and so
    /// count as empty).
    pub fn unsealed_files(&self) -> &[String] {
        &self.unsealed
    }

    /// Installs the prompt (the app does this once its UI is up).
    pub fn set_asker(&self, asker: Arc<dyn AskUser>) {
        *self.asker.write().unwrap_or_else(|p| p.into_inner()) = Some(asker);
    }

    fn asker(&self) -> Option<Arc<dyn AskUser>> {
        self.asker.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// How many prompts are open and unanswered (the menu's attention dot).
    /// Drops prompts older than [`ANSWER_KEPT`] and closes the panels of
    /// the unanswered ones (nobody waits for them any more). The app calls
    /// it from its once-a-second tick, so a panel never outlives its
    /// prompt when no further call comes.
    pub fn prune(&self) {
        self.prune_at(Instant::now());
    }

    pub(crate) fn prune_at(&self, now: Instant) {
        let to_close = Self::expire(&mut self.lock(), now);
        self.close_all(&to_close);
    }

    /// Removes the expired prompts; the ids of the unanswered ones.
    fn expire(g: &mut Inner, now: Instant) -> Vec<u64> {
        let mut to_close = Vec::new();
        g.pending.retain(|p| {
            let keep = now.saturating_duration_since(p.since) < ANSWER_KEPT;
            if !keep && p.answer.is_none() {
                to_close.push(p.id);
            }
            keep
        });
        to_close
    }

    pub fn waiting(&self) -> usize {
        self.lock()
            .pending
            .iter()
            .filter(|p| p.answer.is_none())
            .count()
    }

    /// The person answered prompt `id` (from the panel's hardware-checked
    /// buttons only). False when there is no such prompt.
    pub fn answer(&self, id: u64, a: ApprovalAnswer) -> bool {
        let found = {
            let mut g = self.lock();
            match g.pending.iter_mut().find(|p| p.id == id) {
                Some(p) => {
                    p.answer = Some(a);
                    p.since = Instant::now();
                    true
                }
                None => false,
            }
        };
        self.cv.notify_all();
        found
    }

    /// Whether `s` needs a prompt under `settings` in `session`.
    fn needs_ask(&self, g: &Inner, settings: &Settings, session: &SessionId, s: &StepAsk) -> bool {
        if s.class.app_free {
            return false;
        }
        if settings.approval == Approval::Automatic {
            return false;
        }
        if s.class.always.is_some() {
            return true;
        }
        let Some(key) = s.key() else {
            return true;
        };
        let remembered = g.session.get(session).and_then(|m| m.get(key)).copied();
        match settings.approval {
            Approval::Automatic => false,
            Approval::AskOncePerApp => {
                let kept = settings.ask_memory == AskMemory::UntilRevoked
                    && g.decisions.apps.iter().any(|a| a.key == key);
                !(remembered == Some(Remembered::App) || kept)
            }
            Approval::AskEveryTime => match s.class.kind {
                AskKind::Read => remembered.is_none(),
                AskKind::Act | AskKind::Screenshot => true,
            },
        }
    }

    /// The approval step for one call (or one step of a batch).
    pub fn check(&self, ctx: &CallContext, settings: &Settings, s: &StepAsk) -> Verdict {
        if let Some(d) = batch_allows(s) {
            return if d == Decision::Auto {
                Verdict::Auto
            } else {
                Verdict::Allowed(d)
            };
        }
        if !self.needs_ask(&self.lock(), settings, &ctx.session, s) {
            return Verdict::Auto;
        }
        self.ask_steps(ctx, settings, std::slice::from_ref(s))
            .map(|(v, _)| v)
            .unwrap_or_else(|v| v)
    }

    /// The approval step for a whole batch: one prompt listing its steps
    /// when any step needs one. On `Ok`, the keys of the apps the prompt
    /// covered (for [`BatchGuard::enter`]).
    pub fn check_batch(
        &self,
        ctx: &CallContext,
        settings: &Settings,
        steps: &[StepAsk],
    ) -> Result<(Verdict, HashSet<String>), Verdict> {
        let any = {
            let g = self.lock();
            steps
                .iter()
                .any(|s| self.needs_ask(&g, settings, &ctx.session, s))
        };
        if !any {
            return Ok((Verdict::Auto, HashSet::new()));
        }
        self.ask_steps(ctx, settings, steps)
    }

    fn ask_steps(
        &self,
        ctx: &CallContext,
        settings: &Settings,
        steps: &[StepAsk],
    ) -> Result<(Verdict, HashSet<String>), Verdict> {
        let keys: HashSet<String> = steps
            .iter()
            .filter_map(|s| s.key().map(String::from))
            .collect();
        let all_named = steps.iter().all(|s| s.class.app_free || s.key().is_some());
        let offer_app = settings.approval == Approval::AskOncePerApp
            && all_named
            && !keys.is_empty()
            && steps.iter().all(|s| s.class.always.is_none());
        let req = ApprovalRequest {
            client: ctx.client.display_name.clone(),
            subject: AskSubject::Calls {
                steps: steps.iter().map(|s| s.step.clone()).collect(),
            },
            offer_app,
        };
        let what = if steps.len() == 1 {
            "this step".to_string()
        } else {
            format!("these {} steps", steps.len())
        };
        let answer = match self.ask(ctx, &req) {
            Ok(a) => a,
            Err(Some(a)) => a,
            Err(None) => {
                return Err(Verdict::Refused(
                    Decision::Denied,
                    self.unanswered_error(&what),
                ));
            }
        };
        let mut g = self.lock();
        let decision = match answer {
            ApprovalAnswer::Deny => {
                return Err(Verdict::Refused(Decision::Denied, denied_error(&what)));
            }
            ApprovalAnswer::AllowApp if offer_app => {
                let mem = g.session.entry(ctx.session.clone()).or_default();
                for k in &keys {
                    mem.insert(k.clone(), Remembered::App);
                }
                if settings.ask_memory == AskMemory::UntilRevoked {
                    let now = fm_proto::audit::now_rfc3339();
                    for s in steps {
                        if let Some(app) = &s.step.app
                            && !g.decisions.apps.iter().any(|a| a.key == app.key)
                        {
                            g.decisions.apps.push(RememberedApp {
                                key: app.key.clone(),
                                name: app.name.clone(),
                                bundle_id: app.bundle_id.clone(),
                                allowed_at: now.clone(),
                            });
                        }
                    }
                    g.decisions.version = 1;
                    let file = g.decisions.clone();
                    drop(g);
                    let _ = write_sealed(&self.dir.join(DECISIONS_NAME), &file, &self.seal);
                    return Ok((Verdict::Allowed(Decision::AskedAllowedApp), keys));
                }
                Decision::AskedAllowedApp
            }
            // Allow for this app was not offered: it counts as once.
            ApprovalAnswer::AllowApp | ApprovalAnswer::AllowOnce => {
                if settings.approval == Approval::AskEveryTime {
                    let mem = g.session.entry(ctx.session.clone()).or_default();
                    for k in &keys {
                        mem.entry(k.clone()).or_insert(Remembered::Reads);
                    }
                }
                Decision::AskedAllowedOnce
            }
        };
        Ok((Verdict::Allowed(decision), keys))
    }

    /// Shows the prompt (or finds the same one still open, or already
    /// answered) and waits. `Ok` is a fresh answer; `Err(Some)` an answer
    /// left from an earlier call; `Err(None)` no answer in time.
    fn ask(
        &self,
        ctx: &CallContext,
        req: &ApprovalRequest,
    ) -> Result<ApprovalAnswer, Option<ApprovalAnswer>> {
        let fingerprint = format!(
            "{}\n{}",
            ctx.session,
            serde_json::to_string(req).unwrap_or_default()
        );
        let (id, show, to_close) = {
            let mut g = self.lock();
            let now = Instant::now();
            let to_close = Self::expire(&mut g, now);
            let (id, show) = match g.pending.iter().position(|p| p.fingerprint == fingerprint) {
                Some(i) => {
                    if let Some(a) = g.pending[i].answer {
                        g.pending.remove(i);
                        drop(g);
                        self.close_all(&to_close);
                        return Err(Some(a));
                    }
                    (g.pending[i].id, false)
                }
                None => {
                    let id = g.next_id;
                    g.next_id += 1;
                    g.pending.push(Pending {
                        id,
                        fingerprint: fingerprint.clone(),
                        answer: None,
                        since: now,
                    });
                    (id, true)
                }
            };
            (id, show, to_close)
        };
        self.close_all(&to_close);
        if show {
            match self.asker() {
                Some(a) => a.show(id, req),
                None => {
                    // No way to ask (no UI): never act without the answer.
                    self.lock().pending.retain(|p| p.id != id);
                    return Err(None);
                }
            }
        }
        let start = Instant::now();
        let mut last_progress = Instant::now() - PROGRESS_EVERY;
        let mut g = self.lock();
        loop {
            if let Some(i) = g.pending.iter().position(|p| p.id == id) {
                if let Some(a) = g.pending[i].answer {
                    g.pending.remove(i);
                    drop(g);
                    if let Some(asker) = self.asker() {
                        asker.close(id);
                    }
                    return Ok(a);
                }
            } else {
                // Withdrawn (session ended).
                return Err(None);
            }
            let elapsed = start.elapsed();
            if elapsed >= self.wait || ctx.cancel.is_cancelled() {
                return Err(None);
            }
            if last_progress.elapsed() >= PROGRESS_EVERY {
                last_progress = Instant::now();
                let p = ctx.progress.clone();
                drop(g);
                p.progress(
                    elapsed.as_secs_f64(),
                    Some(self.wait.as_secs_f64()),
                    Some(&format!(
                        "waiting for the user to answer {PRODUCT}'s prompt"
                    )),
                );
                g = self.lock();
                continue;
            }
            let left = (self.wait - elapsed).min(Duration::from_millis(500));
            g = self
                .cv
                .wait_timeout(g, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    fn close_all(&self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        if let Some(a) = self.asker() {
            for id in ids {
                a.close(*id);
            }
        }
    }

    /// Asks before a take-over when the gate is AskFirst. Never remembered:
    /// each take-over asks.
    pub fn ask_takeover(
        &self,
        ctx: &CallContext,
        gate: TakeoverGate,
        app: Option<&TargetIdentity>,
        what: &str,
    ) -> Result<(), ToolError> {
        match gate {
            TakeoverGate::Allowed => return Ok(()),
            TakeoverGate::Never => {
                return Err(ToolError::new(
                    ErrorCode::NeedsTakeover,
                    format!("take-over is turned off in {PRODUCT}'s settings."),
                )
                .with_details(
                    "Try another element or a menu item, or tell the user the step needs the real mouse and keyboard.",
                ));
            }
            TakeoverGate::AskFirst => {}
        }
        let req = ApprovalRequest {
            client: ctx.client.display_name.clone(),
            subject: AskSubject::Takeover {
                app: app.map(AskApp::of),
                what: crate::redact::cut(what, 200),
            },
            offer_app: false,
        };
        match self.ask(ctx, &req) {
            Ok(ApprovalAnswer::Deny) | Err(Some(ApprovalAnswer::Deny)) => {
                Err(denied_error("taking over the mouse and keyboard"))
            }
            Ok(_) | Err(Some(_)) => Ok(()),
            Err(None) => Err(self.unanswered_error("taking over the mouse and keyboard")),
        }
    }

    /// The admission step: `Ok` when the session's client program may use
    /// the tools. Checked at each call; asks once per program.
    pub fn admit(&self, ctx: &CallContext, settings: &Settings) -> Result<(), ToolError> {
        if settings.client_admission == ClientAdmission::Admit {
            return Ok(());
        }
        if self.lock().admitted.contains(&ctx.session) {
            return Ok(());
        }
        if self.lock().refused_clients.contains(&ctx.session) {
            return Err(admission_denied_error());
        }
        let program = client_program(&ctx.client.chain).cloned();
        let key = program.as_ref().map(program_key);
        if let Some(k) = &key
            && self.lock().clients.programs.iter().any(|p| &p.key == k)
        {
            self.lock().admitted.insert(ctx.session.clone());
            return Ok(());
        }
        let words = program
            .as_ref()
            .map(program_words)
            .unwrap_or_else(|| format!("a program {PRODUCT} cannot name"));
        let req = ApprovalRequest {
            client: ctx.client.display_name.clone(),
            subject: AskSubject::Client { program: words },
            offer_app: false,
        };
        let what = format!("this agent program to use {PRODUCT}");
        let what = what.as_str();
        let a = match self.ask(ctx, &req) {
            Ok(a) | Err(Some(a)) => a,
            Err(None) => return Err(self.unanswered_error(what)),
        };
        if a == ApprovalAnswer::Deny {
            self.lock().refused_clients.insert(ctx.session.clone());
            return Err(admission_denied_error());
        }
        let mut g = self.lock();
        g.admitted.insert(ctx.session.clone());
        // A program Familiar cannot name is admitted for this session only.
        if let (Some(p), Some(k)) = (program, key) {
            if !g.clients.programs.iter().any(|c| c.key == k) {
                g.clients.programs.push(KnownClient {
                    key: k,
                    path: p.path.clone(),
                    identifier: p.identifier.clone(),
                    allowed_at: fm_proto::audit::now_rfc3339(),
                });
            }
            g.clients.version = 1;
            let file = g.clients.clone();
            drop(g);
            let _ = write_sealed(&self.dir.join(CLIENTS_NAME), &file, &self.seal);
        }
        Ok(())
    }

    /// The apps remembered until revoked.
    pub fn remembered_apps(&self) -> Vec<RememberedApp> {
        self.lock().decisions.apps.clone()
    }

    /// The admitted client programs.
    pub fn known_clients(&self) -> Vec<KnownClient> {
        self.lock().clients.programs.clone()
    }

    /// Revokes "Allow for this app" for `key`, in every session and on
    /// disk (a tightening: applies at once).
    pub fn revoke_app(&self, key: &str) -> io::Result<bool> {
        let mut g = self.lock();
        let before = g.decisions.apps.len();
        g.decisions.apps.retain(|a| a.key != key);
        let mut found = g.decisions.apps.len() != before;
        for m in g.session.values_mut() {
            found |= m.remove(key).is_some();
        }
        let file = g.decisions.clone();
        drop(g);
        write_sealed(&self.dir.join(DECISIONS_NAME), &file, &self.seal)?;
        Ok(found)
    }

    /// Forgets an admitted program: its next session asks again (sessions
    /// already admitted keep going until they end).
    pub fn forget_client(&self, key: &str) -> io::Result<bool> {
        let mut g = self.lock();
        let before = g.clients.programs.len();
        g.clients.programs.retain(|c| c.key != key);
        let found = g.clients.programs.len() != before;
        let file = g.clients.clone();
        drop(g);
        write_sealed(&self.dir.join(CLIENTS_NAME), &file, &self.seal)?;
        Ok(found)
    }

    /// The error for a prompt that got no answer: the 30 s wait, or no
    /// prompt UI at all (then nothing was shown, and the error says so).
    fn unanswered_error(&self, what: &str) -> ToolError {
        if self.asker().is_none() {
            no_prompt_error(what)
        } else {
            waiting_error(what)
        }
    }

    /// The session ended: its answers and open prompts go.
    pub fn end_session(&self, session: &SessionId) {
        let prefix = format!("{session}\n");
        let gone: Vec<u64> = {
            let mut g = self.lock();
            g.session.remove(session);
            g.admitted.remove(session);
            g.refused_clients.remove(session);
            let gone = g
                .pending
                .iter()
                .filter(|p| p.fingerprint.starts_with(&prefix))
                .map(|p| p.id)
                .collect();
            g.pending.retain(|p| !p.fingerprint.starts_with(&prefix));
            gone
        };
        self.cv.notify_all();
        self.close_all(&gone);
    }
}

/// A sealed JSON file: `None` when missing, unparsable, or (with a key) its
/// seal does not verify; the flag is true when it was there but unsealed.
fn read_sealed<T: for<'de> Deserialize<'de>>(path: &Path, seal: &Seal) -> (Option<T>, bool) {
    let Ok(bytes) = fs::read(path) else {
        return (None, false);
    };
    let parsed = serde_json::from_slice::<T>(&bytes).ok();
    match seal {
        Seal::None => (parsed, false),
        Seal::Unavailable(_) => (None, false),
        Seal::Key(_) => {
            let want = seal.mac(&bytes);
            let have = fs::read_to_string(seal_of(path)).ok();
            if want.is_some() && have.as_deref().map(str::trim) == want.as_deref() {
                (parsed, false)
            } else {
                (None, true)
            }
        }
    }
}

/// `decisions.json` is sealed by `decisions.seal`.
fn seal_of(path: &Path) -> PathBuf {
    path.with_extension("seal")
}

/// Writes `v` (0600, atomic rename), then its seal when there is a key.
fn write_sealed<T: Serialize>(path: &Path, v: &T, seal: &Seal) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut data = serde_json::to_vec_pretty(v).map_err(io::Error::other)?;
    data.push(b'\n');
    write_0600(&path.with_extension("json.tmp"), &data)?;
    fs::rename(path.with_extension("json.tmp"), path)?;
    if let Some(mac) = seal.mac(&data) {
        let tmp = seal_of(path).with_extension("seal.tmp");
        write_0600(&tmp, format!("{mac}\n").as_bytes())?;
        fs::rename(tmp, seal_of(path))?;
    }
    Ok(())
}

fn write_0600(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)
}

/// The step of `client` and session for tests and the page.
pub fn describe_client(c: &ClientInfo) -> Option<String> {
    client_program(&c.chain).map(program_words)
}

/// A scripted prompt for tests: records what it shows and answers from a
/// list (`None` leaves a prompt unanswered).
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::OnceLock;

    type Answerer = Arc<dyn Fn(u64, ApprovalAnswer) -> bool + Send + Sync>;

    #[derive(Default)]
    pub struct FakeAsk {
        pub shown: Mutex<Vec<(u64, ApprovalRequest)>>,
        pub closed: Mutex<Vec<u64>>,
        script: Mutex<VecDeque<Option<ApprovalAnswer>>>,
        answerer: OnceLock<Answerer>,
    }

    impl FakeAsk {
        pub fn new(script: &[Option<ApprovalAnswer>]) -> Arc<FakeAsk> {
            Arc::new(FakeAsk {
                script: Mutex::new(script.iter().copied().collect()),
                ..FakeAsk::default()
            })
        }

        /// Where answers go (the Approvals under test).
        pub fn answers_to(&self, f: impl Fn(u64, ApprovalAnswer) -> bool + Send + Sync + 'static) {
            let _ = self.answerer.set(Arc::new(f));
        }

        pub fn shown(&self) -> Vec<ApprovalRequest> {
            self.shown
                .lock()
                .unwrap()
                .iter()
                .map(|(_, r)| r.clone())
                .collect()
        }

        pub fn last_id(&self) -> u64 {
            self.shown.lock().unwrap().last().map(|(i, _)| *i).unwrap()
        }

        pub fn answer(&self, id: u64, a: ApprovalAnswer) -> bool {
            (self.answerer.get().expect("answers_to was called"))(id, a)
        }
    }

    impl AskUser for FakeAsk {
        fn show(&self, id: u64, req: &ApprovalRequest) {
            self.shown.lock().unwrap().push((id, req.clone()));
            let next = self.script.lock().unwrap().pop_front().flatten();
            if let (Some(a), Some(f)) = (next, self.answerer.get()) {
                // Answer from another thread, as the panel does, after the
                // call started waiting.
                let f = f.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(20));
                    f(id, a);
                });
            }
        }

        fn close(&self, id: u64) {
            self.closed.lock().unwrap().push(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeAsk;
    use super::*;
    use crate::testutil::scratch_dir;
    use fm_proto::approval::{AlwaysAsk, classify};
    use fm_proto::tools::ToolCall;
    use fm_proto::wire::HelloKind;
    use serde_json::json;

    fn approvals(name: &str, seal: Seal, wait_ms: u64) -> (Arc<Approvals>, PathBuf) {
        let path = scratch_dir(name).join("mac-dev").join("settings.json");
        let a = Arc::new(Approvals::with_wait(
            &path,
            seal,
            Duration::from_millis(wait_ms),
        ));
        (a, path)
    }

    fn wire(a: &Arc<Approvals>, fake: &Arc<FakeAsk>) {
        let w = Arc::downgrade(a);
        fake.answers_to(move |id, ans| w.upgrade().is_some_and(|a| a.answer(id, ans)));
        a.set_asker(fake.clone());
    }

    fn ctx(session: &str) -> CallContext {
        CallContext::new(
            SessionId::new(session).unwrap(),
            Arc::new(ClientInfo::named(
                "Claude Code in ~/git/foo",
                HelloKind::Mcp,
            )),
        )
    }

    fn mode(approval: Approval) -> Settings {
        Settings {
            approval,
            ..Settings::default()
        }
    }

    fn target(id: &str, name: &str) -> TargetIdentity {
        TargetIdentity {
            pid: 10,
            bundle_id: Some(id.into()),
            name: name.into(),
            ..TargetIdentity::default()
        }
    }

    fn step(tool: &str, args: serde_json::Value, t: Option<&TargetIdentity>) -> StepAsk {
        let call = ToolCall::parse(tool, args).unwrap();
        StepAsk::new(call.name(), classify(&call), t, call.action_summary())
    }

    fn read_te() -> StepAsk {
        step(
            "mac_read",
            json!({"app": "TextEdit"}),
            Some(&target("com.apple.TextEdit", "TextEdit")),
        )
    }

    fn save_te() -> StepAsk {
        step(
            "mac_menu",
            json!({"app": "TextEdit", "path": "File > Save", "action_summary": "Saves the letter"}),
            Some(&target("com.apple.TextEdit", "TextEdit")),
        )
    }

    #[test]
    fn an_open_prompt_nobody_waits_for_closes_after_answer_kept() {
        let (a, _) = approvals("appr-prune", Seal::None, 30);
        let fake = FakeAsk::new(&[None]);
        wire(&a, &fake);
        let s = mode(Approval::AskEveryTime);
        assert!(matches!(
            a.check(&ctx("s1"), &s, &save_te()),
            Verdict::Refused(_, _)
        ));
        let id = fake.last_id();
        assert_eq!(a.waiting(), 1, "the prompt stays after the call gave up");
        a.prune();
        assert_eq!(a.waiting(), 1, "kept until ANSWER_KEPT");
        assert!(fake.closed.lock().unwrap().is_empty());
        a.prune_at(Instant::now() + ANSWER_KEPT + Duration::from_secs(1));
        assert_eq!(a.waiting(), 0);
        assert_eq!(*fake.closed.lock().unwrap(), vec![id], "its panel closes");
    }

    #[test]
    fn automatic_never_asks() {
        let (a, _) = approvals("appr-auto", Seal::None, 100);
        let fake = FakeAsk::new(&[]);
        wire(&a, &fake);
        let s = Settings::default();
        assert_eq!(a.check(&ctx("s1"), &s, &save_te()), Verdict::Auto);
        let quit = step("mac_quit", json!({"app": "TextEdit"}), None);
        assert_eq!(a.check(&ctx("s1"), &s, &quit), Verdict::Auto);
        assert!(fake.shown().is_empty());
    }

    #[test]
    fn ask_once_per_app_remembers_allow_for_this_app_in_the_session() {
        let (a, _) = approvals("appr-once", Seal::None, 2_000);
        let fake = FakeAsk::new(&[
            Some(ApprovalAnswer::AllowApp),
            Some(ApprovalAnswer::AllowOnce),
            Some(ApprovalAnswer::AllowOnce),
        ]);
        wire(&a, &fake);
        let s = mode(Approval::AskOncePerApp);
        assert_eq!(
            a.check(&ctx("s1"), &s, &read_te()),
            Verdict::Allowed(Decision::AskedAllowedApp)
        );
        let shown = fake.shown();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].offer_app, "Allow for this app is offered");
        // Any later call on TextEdit in this session: no prompt.
        assert_eq!(a.check(&ctx("s1"), &s, &save_te()), Verdict::Auto);
        assert_eq!(fake.shown().len(), 1);
        // Another session asks again (memory: this session).
        assert_eq!(
            a.check(&ctx("s2"), &s, &save_te()),
            Verdict::Allowed(Decision::AskedAllowedOnce)
        );
        // Allow once is not remembered.
        assert_eq!(
            a.check(&ctx("s2"), &s, &save_te()),
            Verdict::Allowed(Decision::AskedAllowedOnce)
        );
        assert_eq!(fake.shown().len(), 3);
        assert!(a.remembered_apps().is_empty(), "nothing written to disk");
    }

    #[test]
    fn close_quit_and_delete_always_ask_even_for_an_allowed_app() {
        let (a, _) = approvals("appr-always", Seal::None, 2_000);
        let fake = FakeAsk::new(&[
            Some(ApprovalAnswer::AllowApp),
            Some(ApprovalAnswer::AllowOnce),
            Some(ApprovalAnswer::Deny),
        ]);
        wire(&a, &fake);
        let s = mode(Approval::AskOncePerApp);
        let te = target("com.apple.TextEdit", "TextEdit");
        a.check(&ctx("s1"), &s, &read_te());
        let del = step(
            "mac_menu",
            json!({"app": "TextEdit", "path": "Edit > Delete"}),
            Some(&te),
        );
        assert_eq!(
            a.check(&ctx("s1"), &s, &del),
            Verdict::Allowed(Decision::AskedAllowedOnce)
        );
        let shown = fake.shown();
        assert!(
            !shown[1].offer_app,
            "never Allow for this app on an always-ask step"
        );
        assert!(shown[1].text().contains("chooses the menu item \"Delete\""));
        let close = step(
            "mac_window",
            json!({"window": "w4", "action": "close"}),
            Some(&te),
        );
        assert_eq!(close.class.always, Some(AlwaysAsk::CloseWindow));
        match a.check(&ctx("s1"), &s, &close) {
            Verdict::Refused(Decision::Denied, e) => {
                assert_eq!(e.code, ErrorCode::Denied);
                assert!(e.message.contains("denied"), "{}", e.message);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ask_every_time_asks_each_action_and_reads_once_per_app() {
        let (a, _) = approvals("appr-every", Seal::None, 2_000);
        let fake = FakeAsk::new(&[Some(ApprovalAnswer::AllowOnce); 4]);
        wire(&a, &fake);
        let s = mode(Approval::AskEveryTime);
        assert_eq!(
            a.check(&ctx("s1"), &s, &read_te()),
            Verdict::Allowed(Decision::AskedAllowedOnce)
        );
        assert!(!fake.shown()[0].offer_app);
        // Reads of TextEdit in this session no longer ask.
        assert_eq!(a.check(&ctx("s1"), &s, &read_te()), Verdict::Auto);
        // Every action asks.
        a.check(&ctx("s1"), &s, &save_te());
        a.check(&ctx("s1"), &s, &save_te());
        let shot = step(
            "mac_computer",
            json!({"action": "screenshot", "window": "w4"}),
            Some(&target("com.apple.TextEdit", "TextEdit")),
        );
        a.check(&ctx("s1"), &s, &shot);
        assert_eq!(fake.shown().len(), 4);
        // mac_context touches no single app.
        let c = step("mac_context", json!({}), None);
        assert_eq!(a.check(&ctx("s1"), &s, &c), Verdict::Auto);
    }

    #[test]
    fn no_answer_in_time_is_permission_required_and_the_retry_finds_the_answer() {
        let (a, _) = approvals("appr-timeout", Seal::None, 150);
        let fake = FakeAsk::new(&[None]);
        wire(&a, &fake);
        let s = mode(Approval::AskEveryTime);
        match a.check(&ctx("s1"), &s, &save_te()) {
            Verdict::Refused(_, e) => {
                assert_eq!(e.code, ErrorCode::PermissionRequired);
                assert!(e.message.contains("prompt stays open"), "{}", e.message);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(a.waiting(), 1, "the prompt stays");
        assert!(fake.closed.lock().unwrap().is_empty());
        // The person answers later; the agent calls again.
        assert!(fake.answer(fake.last_id(), ApprovalAnswer::AllowOnce));
        assert_eq!(
            a.check(&ctx("s1"), &s, &save_te()),
            Verdict::Allowed(Decision::AskedAllowedOnce)
        );
        assert_eq!(fake.shown().len(), 1, "no second prompt");
        assert_eq!(a.waiting(), 0);
        // A different call is a different prompt.
        let quit = step("mac_quit", json!({"app": "TextEdit"}), None);
        assert!(matches!(
            a.check(&ctx("s1"), &s, &quit),
            Verdict::Refused(..)
        ));
        assert_eq!(fake.shown().len(), 2);
        // Ending the session withdraws its prompts.
        a.end_session(&SessionId::new("s1").unwrap());
        assert_eq!(a.waiting(), 0);
        assert_eq!(fake.closed.lock().unwrap().len(), 1);
    }

    #[test]
    fn without_a_prompt_nothing_acts() {
        let (a, _) = approvals("appr-noui", Seal::None, 100);
        let s = mode(Approval::AskOncePerApp);
        // Nothing could be shown: the error never says a prompt is open.
        match a.check(&ctx("s1"), &s, &save_te()) {
            Verdict::Refused(_, e) => {
                assert_eq!(e.code, ErrorCode::Internal);
                assert!(e.render().contains("no prompt is open"), "{}", e.render());
                assert!(!e.render().contains("stays open"), "{}", e.render());
            }
            _ => panic!("acted without a prompt"),
        }
        assert!(matches!(
            a.check(&ctx("s1"), &s, &save_te()),
            Verdict::Refused(
                _,
                ToolError {
                    code: ErrorCode::Internal,
                    ..
                }
            )
        ));
    }

    #[test]
    fn until_revoked_answers_are_sealed_on_disk() {
        let key = Seal::Key(vec![3u8; 32]);
        let (a, path) = approvals("appr-disk", key.clone(), 2_000);
        let fake = FakeAsk::new(&[Some(ApprovalAnswer::AllowApp)]);
        wire(&a, &fake);
        let s = Settings {
            ask_memory: AskMemory::UntilRevoked,
            ..mode(Approval::AskOncePerApp)
        };
        assert_eq!(
            a.check(&ctx("s1"), &s, &read_te()),
            Verdict::Allowed(Decision::AskedAllowedApp)
        );
        let dir = path.parent().unwrap();
        assert!(dir.join("decisions.json").exists());
        assert!(dir.join("decisions.seal").exists());
        // A restart, another session: still allowed.
        let b = Approvals::with_wait(&path, key.clone(), Duration::from_millis(50));
        assert_eq!(b.remembered_apps().len(), 1);
        assert_eq!(b.check(&ctx("s9"), &s, &save_te()), Verdict::Auto);
        // With the memory set back to this session, the file does not count.
        assert!(matches!(
            b.check(&ctx("s9"), &mode(Approval::AskOncePerApp), &save_te()),
            Verdict::Refused(..)
        ));
        // An agent adds an app to the file: the seal no longer verifies,
        // so the file counts as empty and everything asks again.
        let mut text = fs::read_to_string(dir.join("decisions.json")).unwrap();
        text = text.replace("com.apple.textedit", "com.apple.mail");
        fs::write(dir.join("decisions.json"), text).unwrap();
        let c = Approvals::with_wait(&path, key.clone(), Duration::from_millis(50));
        assert!(c.remembered_apps().is_empty());
        assert_eq!(c.unsealed_files(), ["decisions.json".to_string()]);
        // Without the keychain, nothing on disk counts.
        let d = Approvals::with_wait(&path, Seal::Unavailable(-25308), Duration::from_millis(50));
        assert!(d.remembered_apps().is_empty());
        // Revoking removes it everywhere.
        assert!(a.revoke_app("com.apple.textedit").unwrap());
        let e = Approvals::with_wait(&path, key, Duration::from_millis(50));
        assert!(e.remembered_apps().is_empty());
    }

    #[test]
    fn a_batch_asks_once_and_its_pass_covers_only_the_apps_it_named() {
        let (a, _) = approvals("appr-batch", Seal::None, 2_000);
        let fake = FakeAsk::new(&[Some(ApprovalAnswer::AllowOnce); 2]);
        wire(&a, &fake);
        let s = mode(Approval::AskEveryTime);
        let steps = vec![read_te(), save_te(), save_te()];
        let (v, keys) = a.check_batch(&ctx("s1"), &s, &steps).unwrap();
        assert_eq!(v, Verdict::Allowed(Decision::AskedAllowedOnce));
        let shown = fake.shown();
        assert_eq!(shown.len(), 1);
        assert!(
            shown[0].text().contains("run 3 steps"),
            "{}",
            shown[0].text()
        );
        {
            let _pass = BatchGuard::enter(keys, Decision::AskedAllowedOnce);
            for st in &steps {
                assert_eq!(
                    a.check(&ctx("s1"), &s, st),
                    Verdict::Allowed(Decision::AskedAllowedOnce)
                );
            }
            // A step on an app the prompt did not name asks on its own.
            let mail = step(
                "mac_menu",
                json!({"app": "Mail", "path": "Message > Send"}),
                Some(&target("com.apple.mail", "Mail")),
            );
            a.check(&ctx("s1"), &s, &mail);
            assert_eq!(fake.shown().len(), 2);
        }
        // The pass ended with the batch.
        let fake2 = FakeAsk::new(&[None]);
        wire(&a, &fake2);
        assert!(matches!(
            a.check(&ctx("s1"), &s, &save_te()),
            Verdict::Refused(..)
        ));
    }

    #[test]
    fn take_over_gate() {
        let (a, _) = approvals("appr-takeover", Seal::None, 2_000);
        let fake = FakeAsk::new(&[Some(ApprovalAnswer::AllowOnce), Some(ApprovalAnswer::Deny)]);
        wire(&a, &fake);
        let te = target("com.apple.TextEdit", "TextEdit");
        let c = ctx("s1");
        assert!(
            a.ask_takeover(&c, TakeoverGate::Allowed, Some(&te), "click")
                .is_ok()
        );
        let e = a
            .ask_takeover(&c, TakeoverGate::Never, Some(&te), "click")
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NeedsTakeover);
        assert!(
            a.ask_takeover(
                &c,
                TakeoverGate::AskFirst,
                Some(&te),
                "double-click at (10, 20)"
            )
            .is_ok()
        );
        let e = a
            .ask_takeover(&c, TakeoverGate::AskFirst, Some(&te), "drag")
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied);
        let shown = fake.shown();
        assert_eq!(shown.len(), 2, "each take-over asks");
        assert!(
            shown[0]
                .text()
                .contains("take over your mouse and keyboard in TextEdit")
        );
    }

    fn chain_ctx(session: &str, chain: Vec<ChainStep>) -> CallContext {
        let mut c = ClientInfo::named("claude in ~/git/foo", HelloKind::Mcp);
        c.chain = chain;
        CallContext::new(SessionId::new(session).unwrap(), Arc::new(c))
    }

    fn st(pid: i32, path: &str, id: Option<&str>) -> ChainStep {
        ChainStep {
            pid,
            path: path.into(),
            identifier: id.map(String::from),
        }
    }

    #[test]
    fn the_client_program_skips_the_helper_and_shells() {
        let chain = vec![
            st(
                5,
                "/Apps/F.app/Contents/Helpers/familiar-mac",
                Some("io.heretik.familiar-mac.helper"),
            ),
            st(4, "/bin/zsh", Some("com.apple.zsh")),
            st(3, "-zsh", None),
            st(2, "/opt/homebrew/bin/node", None),
            st(
                1,
                "/Applications/Herdr.app/Contents/MacOS/Herdr",
                Some("dev.herdr"),
            ),
        ];
        let p = client_program(&chain).unwrap();
        assert_eq!(p.path, "/opt/homebrew/bin/node");
        assert_eq!(program_key(p), "path:/opt/homebrew/bin/node");
        assert_eq!(program_key(&chain[4]), "id:dev.herdr");
        assert!(client_program(&chain[..3]).is_none());
    }

    #[test]
    fn admission_asks_once_per_program() {
        let key = Seal::Key(vec![5u8; 32]);
        let (a, path) = approvals("appr-admit", key.clone(), 2_000);
        let fake = FakeAsk::new(&[Some(ApprovalAnswer::AllowOnce), Some(ApprovalAnswer::Deny)]);
        wire(&a, &fake);
        let helper = st(9, "/x/familiar-mac", None);
        let claude = vec![
            helper.clone(),
            st(8, "/bin/zsh", None),
            st(7, "/usr/local/bin/claude", None),
        ];
        let pi = vec![helper, st(6, "/usr/local/bin/pi", None)];
        assert!(
            a.admit(&ctx("s1"), &Settings::default()).is_ok(),
            "admit by default"
        );
        let s = Settings {
            client_admission: ClientAdmission::AskOncePerProgram,
            ..Settings::default()
        };
        assert!(a.admit(&chain_ctx("s1", claude.clone()), &s).is_ok());
        assert!(
            fake.shown()[0]
                .text()
                .contains("claude (/usr/local/bin/claude)")
        );
        // The same program in another session, and after a restart: no prompt.
        assert!(a.admit(&chain_ctx("s2", claude.clone()), &s).is_ok());
        let b = Approvals::with_wait(&path, key.clone(), Duration::from_millis(50));
        assert!(b.admit(&chain_ctx("s3", claude.clone()), &s).is_ok());
        assert_eq!(b.known_clients().len(), 1);
        // Another program: denied, so its calls are refused.
        let e = a.admit(&chain_ctx("s4", pi.clone()), &s).unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied);
        assert_eq!(fake.shown().len(), 2);
        assert!(e.render().contains("tools are off for this session"));
        // Its next call is refused at once: no second panel, no wait.
        let e = a.admit(&chain_ctx("s4", pi), &s).unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied);
        assert_eq!(fake.shown().len(), 2, "not asked again");
        // Forgetting a program: its next session asks again.
        assert!(a.forget_client("path:/usr/local/bin/claude").unwrap());
        let c = Approvals::with_wait(&path, key, Duration::from_millis(50));
        assert!(c.admit(&chain_ctx("s5", claude), &s).is_err());
    }
}
