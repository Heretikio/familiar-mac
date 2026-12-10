//! The settings store (DESIGN 11.1): `~/.config/familiar/mac/settings.json`
//! (`mac-dev` for the dev variant), owned and written by the app. When the
//! file changes on disk while the app runs, tightening changes apply at once
//! and loosening changes wait until the person confirms them in a native panel.
//! The fixed refused entries (Familiar for Mac itself among them) are not in
//! the stored list at all, so no edit can remove them.
//!
//! The guard also holds across restarts: next to the file the app keeps the
//! last settings the person confirmed (`settings.confirmed.json`, written only by
//! the app). At start the file is compared with that baseline the same way
//! a change on disk is, so an edit made while the app was not running (or
//! that it was made to quit for) waits for the panel too. A deleted
//! `settings.json` counts as an edit to the defaults: against a baseline,
//! only its tightening parts apply. Without a baseline the defaults are the
//! baseline. The audit is never kept fewer than [`MIN_RETENTION_DAYS`]
//! days, whatever the file says.
//!
//! The baseline sits in a folder an agent's shell can write, so the app
//! seals it ([`Seal`]): `settings.confirmed.seal` holds an HMAC-SHA256 of the
//! baseline file under a secret only the app can read from the login
//! keychain (`fm_sec::seal`). A baseline whose seal does not verify (both
//! files rewritten while the app was down) counts as missing, so the
//! defaults are the baseline and any loosening waits for the panel. So
//! does a missing baseline once one was made before (the seal file is
//! still there, or the keychain secret already existed when the app
//! started), so deleting it cannot pass for a first launch: the menu says
//! so ([`SettingsStore::unsealed_baseline`]). When the keychain cannot be
//! read, the defaults are the baseline too.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use fm_proto::policy::{
    Activation, ActivationRules, DEFAULT_USER_IDLE_MS, RefusalReason, RefusedRules, TargetIdentity,
};
use serde::{Deserialize, Serialize};

use crate::audit::RETENTION_DAYS;

/// The fewest days the audit is kept, whatever the settings say.
pub const MIN_RETENTION_DAYS: u32 = 7;

/// The baseline file next to `settings.json`.
const BASELINE_NAME: &str = "settings.confirmed.json";

/// The baseline's seal next to it.
const SEAL_NAME: &str = "settings.confirmed.seal";

/// How the confirmed baseline is vouched for.
#[derive(Clone, PartialEq, Eq)]
pub enum Seal {
    /// Not sealed: the baseline file is taken as it is (tests, a scratch
    /// HOME, the fake backend).
    None,
    /// The app's secret: a baseline whose seal does not verify counts as
    /// missing.
    Key(Vec<u8>),
    /// The keychain could not be read (the OSStatus): the defaults are the
    /// baseline.
    Unavailable(i32),
}

impl std::fmt::Debug for Seal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Seal::None => f.write_str("Seal::None"),
            // Never print the secret.
            Seal::Key(_) => f.write_str("Seal::Key(<SET>)"),
            Seal::Unavailable(st) => write!(f, "Seal::Unavailable({st})"),
        }
    }
}

impl Seal {
    /// The app's seal from the login keychain, per variant, and whether
    /// the secret was there before this call (so a baseline was made
    /// before: [`BaselineExpected`]).
    pub fn from_keychain(variant: fm_proto::paths::Variant) -> (Seal, BaselineExpected) {
        let service = match variant {
            fm_proto::paths::Variant::Dev => "io.heretik.familiar-mac.dev.settings-seal",
            _ => "io.heretik.familiar-mac.settings-seal",
        };
        match fm_sec::seal::keychain_secret_made(service, "settings.confirmed.json") {
            Ok((k, made)) => (Seal::Key(k), BaselineExpected(!made)),
            Err(st) => (Seal::Unavailable(st), BaselineExpected(false)),
        }
    }

    pub(crate) fn mac(&self, data: &[u8]) -> Option<String> {
        match self {
            Seal::Key(k) => Some(
                fm_sec::seal::hmac_sha256(k, data)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            ),
            _ => None,
        }
    }
}

/// True when a confirmed baseline must already exist (the keychain secret
/// was made on an earlier start, and every start writes the baseline): a
/// missing one was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BaselineExpected(pub bool);

/// Approval mode (DESIGN 11.2). Ordered from loosest to strictest.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    #[default]
    Automatic,
    AskOncePerApp,
    AskEveryTime,
}

/// The take-over gate (DESIGN 11.2), shared with the engine through
/// `Refusals::takeover_gate`. Ordered from loosest to strictest.
pub use fm_proto::approval::TakeoverGate as Takeover;

/// How long "Allow for this app" lasts (DESIGN 11.2 "Ask-once memory").
/// Ordered from loosest to strictest.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum AskMemory {
    /// Kept in `decisions.json` (sealed) until revoked in settings.
    UntilRevoked,
    /// Until the agent session ends.
    #[default]
    ThisSession,
}

/// The password field setting (DESIGN 11.2). Reading a password field is
/// never possible, under any setting (11.4). Ordered from loosest to
/// strictest.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum PasswordFields {
    /// An agent may type into a password field (never read it).
    AllowTyping,
    /// Typing is refused (`refused_field`).
    #[default]
    Never,
}

/// The settings file's version. Version 2 (M3, take-over built): take-over
/// is Never until the user turns it on. A version 1 file's take-over value
/// is read as Never, since every value acted as Never before M3 built the
/// lease; the file is rewritten as version 2 at the next start.
pub const SETTINGS_VERSION: u32 = 2;

/// Which agent programs may connect (DESIGN 11.2 "New client programs").
/// Ordered from loosest to strictest.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientAdmission {
    /// Every program the peer check admits.
    #[default]
    Admit,
    /// A program not seen before waits for the person's answer.
    AskOncePerProgram,
}

/// What `settings.json` holds (M1, plus the M4 approval settings).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub approval: Approval,
    pub takeover: Takeover,
    /// The removable part of the always-refused list.
    pub refused: RefusedRules,
    pub audit_retention_days: u32,
    /// Record lengths only, never typed text.
    pub audit_lengths_only: bool,
    /// Whether a step the background cannot do may bring its app forward
    /// for that step alone (DECISIONS 25): `allow` or `never`.
    pub activation: Activation,
    /// The user counts as active (and no app is brought forward) when the
    /// last real input came less than this many milliseconds ago.
    pub user_idle_ms: u64,
    /// How long "Allow for this app" lasts.
    pub ask_memory: AskMemory,
    /// Whether agents may type into password fields (never read them).
    pub password_fields: PasswordFields,
    /// Which agent programs may connect.
    pub client_admission: ClientAdmission,
}

impl Settings {
    /// An older file brought to [`SETTINGS_VERSION`]: a version 1
    /// take-over value reads as Never (what it did then). Only ever
    /// tightens.
    pub fn migrated(mut self) -> Settings {
        if self.version < 2 {
            self.takeover = Takeover::Never;
        }
        self.version = self.version.max(SETTINGS_VERSION);
        self
    }

    /// The audit retention in force: the setting, but never below the floor.
    pub fn retention_days(&self) -> u32 {
        self.audit_retention_days.max(MIN_RETENTION_DAYS)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            version: SETTINGS_VERSION,
            approval: Approval::Automatic,
            // Off until the user turns it on (DECISIONS provisional,
            // take-over package): the live test needs a person present.
            takeover: Takeover::Never,
            refused: RefusedRules::defaults(),
            audit_retention_days: RETENTION_DAYS,
            audit_lengths_only: false,
            activation: Activation::Allow,
            user_idle_ms: DEFAULT_USER_IDLE_MS,
            ask_memory: AskMemory::ThisSession,
            password_fields: PasswordFields::Never,
            client_admission: ClientAdmission::Admit,
        }
    }
}

fn has_app(r: &RefusedRules, id: &str) -> bool {
    r.apps.iter().any(|a| a.bundle_id.eq_ignore_ascii_case(id))
}

fn has_pane(r: &RefusedRules, pane: &str) -> bool {
    let n = fm_proto::text::normalize_title(pane);
    r.settings_panes
        .iter()
        .any(|p| fm_proto::text::normalize_title(p) == n)
}

/// Every way `new` is looser than `old`, in words (empty when it is not).
pub fn loosening(old: &Settings, new: &Settings) -> Vec<String> {
    let mut out = Vec::new();
    for a in &old.refused.apps {
        if !has_app(&new.refused, &a.bundle_id) {
            out.push(format!(
                "removes {} ({}) from the always-refused list",
                a.label, a.bundle_id
            ));
        }
    }
    for p in &old.refused.settings_panes {
        if !has_pane(&new.refused, p) {
            out.push(format!(
                "removes the System Settings pane {p:?} from the always-refused list"
            ));
        }
    }
    if new.approval < old.approval {
        out.push(format!(
            "changes approval from {:?} to {:?}",
            old.approval, new.approval
        ));
    }
    if new.takeover < old.takeover {
        out.push(format!(
            "changes take-over from {:?} to {:?}",
            old.takeover, new.takeover
        ));
    }
    if new.audit_retention_days < old.audit_retention_days {
        out.push(format!(
            "keeps the audit {} days instead of {}",
            new.audit_retention_days, old.audit_retention_days
        ));
    }
    if new.audit_lengths_only && !old.audit_lengths_only {
        out.push("records only lengths in the audit".to_string());
    }
    if new.activation < old.activation {
        out.push(format!(
            "changes bringing apps forward for a step from {:?} to {:?}",
            old.activation, new.activation
        ));
    }
    if new.user_idle_ms < old.user_idle_ms {
        out.push(format!(
            "brings apps forward after {} ms without input instead of {} ms",
            new.user_idle_ms, old.user_idle_ms
        ));
    }
    if new.ask_memory < old.ask_memory {
        out.push("keeps \"Allow for this app\" answers across sessions until revoked".into());
    }
    if new.password_fields < old.password_fields {
        out.push("lets agents type into password fields (never read them)".into());
    }
    if new.client_admission < old.client_admission {
        out.push("admits new agent programs without asking".into());
    }
    out
}

/// `new` with every loosening part replaced by `old`'s stricter value:
/// what applies at once while the loosening waits.
pub fn tighten_only(old: &Settings, new: &Settings) -> Settings {
    let mut s = new.clone();
    for a in &old.refused.apps {
        if !has_app(&s.refused, &a.bundle_id) {
            s.refused.apps.push(a.clone());
        }
    }
    for p in &old.refused.settings_panes {
        if !has_pane(&s.refused, p) {
            s.refused.settings_panes.push(p.clone());
        }
    }
    s.approval = s.approval.max(old.approval);
    s.takeover = s.takeover.max(old.takeover);
    s.audit_retention_days = s.audit_retention_days.max(old.audit_retention_days);
    s.audit_lengths_only = s.audit_lengths_only && old.audit_lengths_only;
    s.activation = s.activation.max(old.activation);
    s.user_idle_ms = s.user_idle_ms.max(old.user_idle_ms);
    s.ask_memory = s.ask_memory.max(old.ask_memory);
    s.password_fields = s.password_fields.max(old.password_fields);
    s.client_admission = s.client_admission.max(old.client_admission);
    s
}

/// A loosening edit waiting for confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub settings: Settings,
    pub reasons: Vec<String>,
    /// Which held edit this is: a new number each time a change on disk
    /// replaces it, so a panel that showed one edit can only confirm that
    /// edit ([`SettingsStore::confirm_held`]).
    pub generation: u64,
}

/// What one poll found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    /// The file did not change.
    Unchanged,
    /// A tightening (or neutral) change, applied.
    Applied,
    /// The tightening parts applied; the loosening parts are held.
    Held(Vec<String>),
    /// The file could not be read or parsed; nothing changed.
    Invalid(String),
}

struct Inner {
    effective: Settings,
    held: Option<Held>,
    /// The generation the next held edit gets.
    next_generation: u64,
    /// mtime and length of the file as last seen (ours or the person's).
    seen: Option<(SystemTime, u64)>,
}

/// The store: the effective settings, the held edit, and the file.
pub struct SettingsStore {
    path: PathBuf,
    inner: Mutex<Inner>,
    seal: Seal,
    /// At start the baseline was there but its seal did not verify.
    unsealed_baseline: bool,
    /// Ask-mode answers, admitted programs and open prompts (M4).
    pub approvals: crate::approvals::Approvals,
}

/// What a change proposed by the settings page did (DESIGN 11.5: the page
/// proposes; tightening applies at once, loosening waits for the native
/// panel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proposed {
    /// Nothing differs from the settings in force.
    Unchanged,
    /// A tightening (or neutral) change, applied and written.
    Applied,
    /// The tightening parts applied; the loosening parts wait for the panel.
    Held(Vec<String>),
}

/// How the store started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// No file and no baseline: defaults were written (first launch).
    Created,
    /// No file, but a baseline was there: the last confirmed settings (the
    /// defaults when its seal did not verify) were written back. Deleting
    /// the file never resets the settings to the looser defaults.
    Restored,
    Read,
    /// The file is looser than the last confirmed settings (edited while the
    /// app was not running): the tightening parts apply, the rest is held.
    ReadHeld(Vec<String>),
    /// The file is not valid; the last confirmed settings (else the
    /// defaults) are used and the file is left alone.
    Invalid(String),
}

impl SettingsStore {
    /// Reads the file, or writes the defaults when there is none, and
    /// compares it with the last confirmed settings.
    pub fn open(path: PathBuf) -> (SettingsStore, Loaded) {
        SettingsStore::open_sealed(path, Seal::None)
    }

    /// [`SettingsStore::open`] with the baseline checked against `seal`.
    pub fn open_sealed(path: PathBuf, seal: Seal) -> (SettingsStore, Loaded) {
        SettingsStore::open_expecting(path, seal, BaselineExpected(false))
    }

    /// [`SettingsStore::open_sealed`], told whether a baseline must exist
    /// (the keychain secret was made before this start).
    pub fn open_expecting(
        path: PathBuf,
        seal: Seal,
        expected: BaselineExpected,
    ) -> (SettingsStore, Loaded) {
        let (baseline, unsealed_baseline) = read_baseline(&path, &seal, expected);
        // A baseline file there (even one whose seal fails), or one that is
        // missing though it must exist: a deleted settings.json is never a
        // first launch.
        let had_baseline = baseline_path(&path).exists() || unsealed_baseline;
        let baseline = baseline.unwrap_or_default();
        let old_file = file_version(&path).is_some_and(|v| v < SETTINGS_VERSION);
        let (effective, held, loaded) = match read_file(&path) {
            Ok(Some(disk)) => {
                let reasons = loosening(&baseline, &disk);
                if reasons.is_empty() {
                    (disk, None, Loaded::Read)
                } else {
                    let effective = tighten_only(&baseline, &disk);
                    let held = Held {
                        settings: disk,
                        reasons: reasons.clone(),
                        generation: 1,
                    };
                    (effective, Some(held), Loaded::ReadHeld(reasons))
                }
            }
            Ok(None) if had_baseline => (baseline, None, Loaded::Restored),
            Ok(None) => (Settings::default(), None, Loaded::Created),
            Err(e) => (baseline, None, Loaded::Invalid(e)),
        };
        let approvals = crate::approvals::Approvals::open(&path, seal.clone());
        let store = SettingsStore {
            path,
            inner: Mutex::new(Inner {
                effective,
                held,
                next_generation: 2,
                seen: None,
            }),
            seal,
            unsealed_baseline,
            approvals,
        };
        if matches!(loaded, Loaded::Created | Loaded::Restored)
            || (old_file && loaded == Loaded::Read)
        {
            // A first launch, a deleted file written back, or a version 1
            // file brought up to date (only tighter), so a later edit of the
            // file is a version 2 edit.
            let _ = store.write_effective();
        } else {
            let _ = store.write_baseline();
        }
        store.lock().seen = file_stamp(&store.path);
        (store, loaded)
    }

    /// Records the effective settings as the confirmed baseline, sealed.
    fn write_baseline(&self) -> io::Result<()> {
        let s = self.effective();
        write_baseline_file(&self.path, &s, &self.seal)
    }

    /// How the baseline is sealed.
    pub fn seal(&self) -> &Seal {
        &self.seal
    }

    /// True when, at start, a baseline was there but its seal did not
    /// verify (both files rewritten while the app was down), or it was
    /// missing though one had been made before: the defaults were the
    /// baseline instead.
    pub fn unsealed_baseline(&self) -> bool {
        self.unsealed_baseline
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn effective(&self) -> Settings {
        self.lock().effective.clone()
    }

    pub fn held(&self) -> Option<Held> {
        self.lock().held.clone()
    }

    /// Checks the file for a change (called every second).
    pub fn poll(&self) -> PollOutcome {
        let stamp = file_stamp(&self.path);
        {
            let g = self.lock();
            if stamp == g.seen {
                return PollOutcome::Unchanged;
            }
        }
        let disk = match read_file(&self.path) {
            Ok(Some(s)) => s,
            Ok(None) => {
                // Deleted: the defaults are at least as strict as anything
                // the list could be loosened to, except entries the person added.
                let mut g = self.lock();
                g.seen = stamp;
                return PollOutcome::Invalid("the settings file was removed".into());
            }
            Err(e) => {
                self.lock().seen = stamp;
                return PollOutcome::Invalid(e);
            }
        };
        let outcome = {
            let mut g = self.lock();
            g.seen = stamp;
            let reasons = loosening(&g.effective, &disk);
            if reasons.is_empty() {
                g.effective = disk;
                g.held = None;
                PollOutcome::Applied
            } else {
                g.effective = tighten_only(&g.effective, &disk);
                let generation = g.next_generation;
                g.next_generation += 1;
                g.held = Some(Held {
                    settings: disk,
                    reasons: reasons.clone(),
                    generation,
                });
                PollOutcome::Held(reasons)
            }
        };
        // What applies is never looser than the baseline, so it becomes it.
        let _ = self.write_baseline();
        outcome
    }

    /// The person confirmed the held edit (from the native panel only).
    /// `generation` is the held edit the panel showed: when the file was
    /// changed again since, the edit held now is a different one and
    /// nothing is applied (false).
    pub fn confirm_held(&self, generation: u64) -> bool {
        let confirmed = {
            let mut g = self.lock();
            match g.held.take() {
                Some(h) if h.generation == generation => {
                    g.effective = h.settings;
                    true
                }
                other => {
                    g.held = other;
                    false
                }
            }
        };
        if confirmed {
            // The file too: a change proposed by the settings page was
            // never written while it waited.
            let _ = self.write_effective();
        }
        confirmed
    }

    /// A change from the settings page: applies when it tightens (or
    /// changes nothing looser), else applies its tightening parts and
    /// holds the rest for the native confirmation panel. The file always
    /// holds the settings in force.
    pub fn propose(&self, new: Settings) -> io::Result<Proposed> {
        let outcome = {
            let mut g = self.lock();
            if new == g.effective {
                return Ok(Proposed::Unchanged);
            }
            let reasons = loosening(&g.effective, &new);
            if reasons.is_empty() {
                g.effective = new;
                g.held = None;
                Proposed::Applied
            } else {
                g.effective = tighten_only(&g.effective, &new);
                let generation = g.next_generation;
                g.next_generation += 1;
                g.held = Some(Held {
                    settings: new,
                    reasons: reasons.clone(),
                    generation,
                });
                Proposed::Held(reasons)
            }
        };
        self.write_effective()?;
        Ok(outcome)
    }

    /// The person kept the current settings: the held edit is dropped and the
    /// file is rewritten with the effective settings.
    pub fn reject_held(&self) -> io::Result<()> {
        self.lock().held = None;
        self.write_effective()
    }

    /// Writes the effective settings to the file and the baseline (atomic
    /// renames).
    pub fn write_effective(&self) -> io::Result<()> {
        let s = self.effective();
        write_json(&self.path, &s)?;
        self.lock().seen = file_stamp(&self.path);
        write_baseline_file(&self.path, &s, &self.seal)
    }

    /// The refusal check over the effective list plus the fixed entries.
    pub fn check(&self, t: &TargetIdentity) -> Option<RefusalReason> {
        self.lock().effective.refused.check(t)
    }
}

impl fm_proto::handler::Refusals for SettingsStore {
    fn check(&self, target: &TargetIdentity) -> Option<RefusalReason> {
        SettingsStore::check(self, target)
    }

    fn activation(&self) -> ActivationRules {
        let s = &self.lock().effective;
        ActivationRules {
            activation: s.activation,
            user_idle_ms: s.user_idle_ms,
        }
    }

    fn takeover_gate(&self) -> Takeover {
        self.lock().effective.takeover
    }

    fn ask_takeover(
        &self,
        ctx: &fm_proto::handler::CallContext,
        app: Option<&TargetIdentity>,
        what: &str,
    ) -> Result<(), fm_proto::errors::ToolError> {
        let gate = self.lock().effective.takeover;
        self.approvals.ask_takeover(ctx, gate, app, what)
    }

    fn password_typing_allowed(&self) -> bool {
        self.lock().effective.password_fields == PasswordFields::AllowTyping
    }

    fn approval_words(&self) -> &'static str {
        match self.lock().effective.approval {
            Approval::Automatic => "automatic",
            Approval::AskOncePerApp => "ask once per app",
            Approval::AskEveryTime => "ask every time",
        }
    }
}

fn baseline_path(settings: &Path) -> PathBuf {
    settings.with_file_name(BASELINE_NAME)
}

fn seal_path(settings: &Path) -> PathBuf {
    settings.with_file_name(SEAL_NAME)
}

/// The version the file at `path` says it is, when it parses.
fn file_version(path: &Path) -> Option<u32> {
    let text = fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(v.get("version").and_then(|x| x.as_u64()).unwrap_or(0) as u32)
}

/// The confirmed baseline as `seal` allows it: `None` when there is none,
/// it does not parse, its seal does not verify, or the keychain could not
/// be read. The flag is true when a baseline was there but not sealed, or
/// is missing though one was made before.
fn read_baseline(
    settings: &Path,
    seal: &Seal,
    expected: BaselineExpected,
) -> (Option<Settings>, bool) {
    let bytes = match fs::read(baseline_path(settings)) {
        Ok(b) => b,
        // Missing: removed, when a seal of it is still there or one must
        // exist; else a first start.
        Err(_) => {
            let removed =
                matches!(seal, Seal::Key(_)) && (expected.0 || seal_path(settings).exists());
            return (None, removed);
        }
    };
    let parsed = serde_json::from_slice::<Settings>(&bytes)
        .ok()
        .map(Settings::migrated);
    match seal {
        Seal::None => (parsed, false),
        Seal::Unavailable(_) => (None, false),
        Seal::Key(_) => {
            let want = seal.mac(&bytes);
            let have = fs::read_to_string(seal_path(settings)).ok();
            if want.is_some() && have.as_deref().map(str::trim) == want.as_deref() {
                (parsed, false)
            } else {
                (None, true)
            }
        }
    }
}

/// Writes the baseline, then its seal (when there is a key).
fn write_baseline_file(settings: &Path, s: &Settings, seal: &Seal) -> io::Result<()> {
    let path = baseline_path(settings);
    write_json(&path, s)?;
    if let Some(mac) = seal.mac(&fs::read(&path)?) {
        let tmp = seal_path(settings).with_extension("seal.tmp");
        {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(mac.as_bytes())?;
            f.write_all(b"\n")?;
        }
        fs::rename(&tmp, seal_path(settings))?;
    }
    Ok(())
}

/// Writes `s` to `path` through a 0600 temp file and a rename.
fn write_json(path: &Path, s: &Settings) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut data = serde_json::to_vec_pretty(s).map_err(io::Error::other)?;
    data.push(b'\n');
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&data)?;
    }
    fs::rename(&tmp, path)
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn read_file(path: &Path) -> Result<Option<Settings>, String> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Settings>(&text)
            .map(|s| Some(s.migrated()))
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::scratch_dir;
    use std::time::Duration;

    fn target(id: &str) -> TargetIdentity {
        TargetIdentity {
            pid: 10,
            bundle_id: Some(id.into()),
            name: id.into(),
            ..Default::default()
        }
    }

    /// Writes the file with a later mtime so the poll sees a change even
    /// within the file system's timestamp resolution.
    fn write_disk(store: &SettingsStore, s: &Settings, bump: u64) {
        fs::write(store.path(), serde_json::to_vec_pretty(s).unwrap()).unwrap();
        let t = SystemTime::now() + Duration::from_secs(bump);
        fs::File::options()
            .write(true)
            .open(store.path())
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    /// Confirms the edit held now, as the panel that showed it would.
    fn confirm(store: &SettingsStore) -> bool {
        store
            .held()
            .is_some_and(|h| store.confirm_held(h.generation))
    }

    fn open_scratch(name: &str) -> SettingsStore {
        let dir = scratch_dir(name);
        let (store, loaded) = SettingsStore::open(dir.join("mac-dev").join("settings.json"));
        assert_eq!(loaded, Loaded::Created);
        assert!(store.path().exists(), "defaults written on first launch");
        store
    }

    #[test]
    fn removing_a_refused_entry_on_disk_is_held() {
        let store = open_scratch("settings-loosen");
        assert_eq!(store.poll(), PollOutcome::Unchanged);
        let mut disk = store.effective();
        disk.refused.remove_app("com.apple.keychainaccess").unwrap();
        write_disk(&store, &disk, 5);
        match store.poll() {
            PollOutcome::Held(r) => assert!(r[0].contains("Keychain Access"), "{r:?}"),
            other => panic!("{other:?}"),
        }
        // Still refused while held.
        assert!(store.check(&target("com.apple.keychainaccess")).is_some());
        assert!(store.held().is_some());
        // Keeping the current settings rewrites the file.
        store.reject_held().unwrap();
        assert!(store.held().is_none());
        let back: Settings =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert!(has_app(&back.refused, "com.apple.keychainaccess"));
        assert_eq!(
            store.poll(),
            PollOutcome::Unchanged,
            "our own write is not a change"
        );
    }

    #[test]
    fn a_confirmed_loosening_applies() {
        let store = open_scratch("settings-confirm");
        let mut disk = store.effective();
        disk.refused.remove_app("com.apple.keychainaccess").unwrap();
        write_disk(&store, &disk, 5);
        assert!(matches!(store.poll(), PollOutcome::Held(_)));
        assert!(confirm(&store));
        assert!(store.check(&target("com.apple.keychainaccess")).is_none());
        assert!(!confirm(&store));
    }

    #[test]
    fn adding_a_refused_entry_applies_at_once() {
        let store = open_scratch("settings-tighten");
        let mut disk = store.effective();
        disk.refused.add_app("com.example.vault", "Vault");
        disk.approval = Approval::AskEveryTime;
        write_disk(&store, &disk, 5);
        assert_eq!(store.poll(), PollOutcome::Applied);
        assert!(store.check(&target("com.example.vault")).is_some());
        assert_eq!(store.effective().approval, Approval::AskEveryTime);
        assert!(store.held().is_none());
    }

    #[test]
    fn a_mixed_edit_applies_its_tightening_part_and_holds_the_rest() {
        let store = open_scratch("settings-mixed");
        let mut disk = store.effective();
        disk.refused.add_app("com.example.vault", "Vault");
        disk.refused.remove_app("com.1password.1password").unwrap();
        write_disk(&store, &disk, 5);
        assert!(matches!(store.poll(), PollOutcome::Held(_)));
        assert!(store.check(&target("com.example.vault")).is_some());
        assert!(store.check(&target("com.1password.1password")).is_some());
    }

    #[test]
    fn familiar_itself_cannot_be_removed() {
        let store = open_scratch("settings-fixed");
        // Even an emptied list, confirmed, keeps the fixed entries.
        let mut disk = store.effective();
        disk.refused.clear();
        write_disk(&store, &disk, 5);
        assert!(matches!(store.poll(), PollOutcome::Held(_)));
        confirm(&store);
        assert!(store.effective().refused.apps.is_empty());
        for id in ["io.heretik.familiar-mac", "io.heretik.familiar-mac.dev"] {
            assert!(
                matches!(store.check(&target(id)), Some(RefusalReason::Fixed { .. })),
                "{id}"
            );
        }
        // And the stored list cannot even express removing it.
        let mut s = Settings::default();
        assert!(s.refused.remove_app("io.heretik.familiar-mac").is_err());
    }

    #[test]
    fn an_invalid_file_changes_nothing() {
        let store = open_scratch("settings-invalid");
        fs::write(store.path(), "{ not json").unwrap();
        fs::File::options()
            .write(true)
            .open(store.path())
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(9))
            .unwrap();
        assert!(matches!(store.poll(), PollOutcome::Invalid(_)));
        assert!(store.check(&target("com.apple.keychainaccess")).is_some());
        // Loading an invalid file keeps the defaults and leaves it alone.
        let (s2, loaded) = SettingsStore::open(store.path().to_path_buf());
        assert!(matches!(loaded, Loaded::Invalid(_)));
        assert_eq!(s2.effective(), Settings::default());
        assert_eq!(fs::read_to_string(store.path()).unwrap(), "{ not json");
    }

    #[test]
    fn loosening_rules() {
        let a = Settings {
            takeover: Takeover::Allowed,
            ..Settings::default()
        };
        let mut b = a.clone();
        b.takeover = Takeover::Never;
        assert!(loosening(&a, &b).is_empty());
        assert!(!loosening(&b, &a).is_empty());
        let mut c = a.clone();
        c.audit_retention_days = 7;
        assert_eq!(loosening(&a, &c).len(), 1);
        assert_eq!(tighten_only(&a, &c).audit_retention_days, 30);
        let mut d = a.clone();
        d.refused.remove_pane("Privacy & Security");
        assert_eq!(loosening(&a, &d).len(), 1);
        assert!(has_pane(
            &tighten_only(&a, &d).refused,
            "Privacy & Security"
        ));
    }

    #[test]
    fn take_over_is_off_until_the_user_turns_it_on_and_a_version_1_file_reads_as_off() {
        use fm_proto::handler::Refusals;
        // New installs: Never.
        assert_eq!(Settings::default().takeover, Takeover::Never);
        assert_eq!(Settings::default().version, SETTINGS_VERSION);
        // A version 1 file said "allowed" while every value acted as Never.
        let dir = scratch_dir("settings-v1");
        let path = dir.join("settings.json");
        fs::write(&path, r#"{"version":1,"takeover":"allowed"}"#).unwrap();
        let (store, loaded) = SettingsStore::open(path.clone());
        assert_eq!(loaded, Loaded::Read);
        assert_eq!(store.takeover_gate(), Takeover::Never);
        // Rewritten as version 2, so the user's next edit counts.
        let on_disk: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk["version"], 2);
        assert_eq!(on_disk["takeover"], "never");
        // Turning it on is loosening: held for the native confirmation.
        let mut on = store.effective();
        on.takeover = Takeover::Allowed;
        assert_eq!(loosening(&store.effective(), &on).len(), 1);
        write_disk(&store, &on, 5);
        assert!(matches!(store.poll(), PollOutcome::Held(_)));
        assert_eq!(store.takeover_gate(), Takeover::Never);
        assert!(confirm(&store));
        assert_eq!(store.takeover_gate(), Takeover::Allowed);
        // A version 2 file keeps its value.
        let (again, _) = SettingsStore::open(path);
        assert_eq!(again.takeover_gate(), Takeover::Allowed);
    }

    #[test]
    fn activation_defaults_to_allow_and_turning_it_back_on_is_loosening() {
        use fm_proto::handler::Refusals;
        let a = Settings::default();
        assert_eq!(a.activation, Activation::Allow);
        assert_eq!(a.user_idle_ms, 2_000);
        let mut never = a.clone();
        never.activation = Activation::Never;
        assert!(loosening(&a, &never).is_empty(), "never is tighter");
        assert_eq!(loosening(&never, &a).len(), 1);
        assert_eq!(tighten_only(&never, &a).activation, Activation::Never);
        let mut quick = a.clone();
        quick.user_idle_ms = 500;
        assert_eq!(
            loosening(&a, &quick).len(),
            1,
            "a shorter idle time is looser"
        );
        assert_eq!(tighten_only(&a, &quick).user_idle_ms, 2_000);
        // A file without the new keys reads as the defaults.
        let old: Settings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(old.activation, Activation::Allow);
        assert_eq!(old.user_idle_ms, 2_000);
        let json = serde_json::to_value(&never).unwrap();
        assert_eq!(json["activation"], "never");
        // The engine reads the effective settings through Refusals.
        let store = open_scratch("activation");
        assert_eq!(
            store.activation(),
            fm_proto::policy::ActivationRules::default()
        );
    }

    #[test]
    fn a_loosening_made_while_the_app_was_down_is_held_at_the_next_start() {
        let store = open_scratch("settings-restart");
        let path = store.path().to_path_buf();
        let mut loose = store.effective();
        loose
            .refused
            .apps
            .retain(|a| a.bundle_id != "com.1password.1password");
        loose.audit_retention_days = 0;
        drop(store);
        // An agent edits the file, quits the app and calls a tool.
        fs::write(&path, serde_json::to_vec_pretty(&loose).unwrap()).unwrap();
        let (store, loaded) = SettingsStore::open(path.clone());
        let Loaded::ReadHeld(reasons) = loaded else {
            panic!("{loaded:?}")
        };
        assert!(
            reasons
                .iter()
                .any(|r| r.contains("com.1password.1password"))
        );
        assert!(store.check(&target("com.1password.1password")).is_some());
        assert_eq!(store.effective().audit_retention_days, RETENTION_DAYS);
        assert!(store.held().is_some());
        // Restarting again before the person answers changes nothing.
        drop(store);
        let (store, loaded) = SettingsStore::open(path.clone());
        assert!(matches!(loaded, Loaded::ReadHeld(_)), "{loaded:?}");
        assert!(store.check(&target("com.1password.1password")).is_some());
        // Once the person confirms, the next start reads it as it is.
        assert!(confirm(&store));
        drop(store);
        let (store, loaded) = SettingsStore::open(path);
        assert_eq!(loaded, Loaded::Read);
        assert!(store.check(&target("com.1password.1password")).is_none());
    }

    #[test]
    fn without_a_baseline_the_defaults_are_the_baseline() {
        let store = open_scratch("settings-nobase");
        let path = store.path().to_path_buf();
        let mut loose = store.effective();
        loose.refused.apps.clear();
        drop(store);
        fs::write(&path, serde_json::to_vec_pretty(&loose).unwrap()).unwrap();
        fs::remove_file(baseline_path(&path)).unwrap();
        let (store, loaded) = SettingsStore::open(path);
        assert!(matches!(loaded, Loaded::ReadHeld(_)), "{loaded:?}");
        assert!(store.check(&target("com.1password.1password")).is_some());
    }

    #[test]
    fn a_sealed_baseline_rewritten_by_someone_else_counts_as_missing() {
        let dir = scratch_dir("settings-sealed");
        let path = dir.join("mac-dev").join("settings.json");
        let key = Seal::Key(vec![7u8; 32]);
        let (store, loaded) = SettingsStore::open_sealed(path.clone(), key.clone());
        assert_eq!(loaded, Loaded::Created);
        assert!(seal_path(&path).exists());
        // The person loosens through the panel: confirmed and sealed.
        let mut loose = store.effective();
        loose
            .refused
            .apps
            .retain(|a| a.bundle_id != "com.1password.1password");
        write_disk(&store, &loose, 5);
        assert!(matches!(store.poll(), PollOutcome::Held(_)));
        assert!(confirm(&store));
        drop(store);
        // A restart keeps the person's confirmed setting without asking again.
        let (store, loaded) = SettingsStore::open_sealed(path.clone(), key.clone());
        assert_eq!(loaded, Loaded::Read);
        assert!(!store.unsealed_baseline());
        assert!(store.check(&target("com.1password.1password")).is_none());
        drop(store);
        // An agent rewrites both files the same while the app is down.
        let mut looser = loose.clone();
        looser.refused.apps.clear();
        looser.user_idle_ms = 0;
        fs::write(&path, serde_json::to_vec_pretty(&looser).unwrap()).unwrap();
        fs::write(
            baseline_path(&path),
            serde_json::to_vec_pretty(&looser).unwrap(),
        )
        .unwrap();
        let (store, loaded) = SettingsStore::open_sealed(path.clone(), key.clone());
        assert!(store.unsealed_baseline());
        let Loaded::ReadHeld(reasons) = loaded else {
            panic!("{loaded:?}")
        };
        assert!(!reasons.is_empty());
        // The defaults apply until the person confirms.
        assert!(store.check(&target("com.1password.1password")).is_some());
        assert!(store.held().is_some());
        // Rewriting the seal file too does not help without the secret.
        drop(store);
        fs::write(seal_path(&path), "00".repeat(32)).unwrap();
        let (store, _) = SettingsStore::open_sealed(path.clone(), key);
        assert!(store.unsealed_baseline());
        assert!(store.check(&target("com.1password.1password")).is_some());
        // Without the keychain, the defaults are the baseline.
        drop(store);
        let (store, loaded) = SettingsStore::open_sealed(path, Seal::Unavailable(-25308));
        assert!(matches!(loaded, Loaded::ReadHeld(_)), "{loaded:?}");
        assert!(store.check(&target("com.1password.1password")).is_some());
        assert_eq!(format!("{:?}", Seal::Key(vec![1])), "Seal::Key(<SET>)");
    }

    /// A sealed store the person tightened: approval ask every time, take-over
    /// never, 90 days of audit, Messages added to the refused list.
    fn tightened(name: &str) -> (PathBuf, Seal) {
        let dir = scratch_dir(name);
        let path = dir.join("mac-dev").join("settings.json");
        let key = Seal::Key(vec![9u8; 32]);
        let (store, loaded) = SettingsStore::open_sealed(path.clone(), key.clone());
        assert_eq!(loaded, Loaded::Created);
        let mut tight = store.effective();
        tight.approval = Approval::AskEveryTime;
        tight.takeover = Takeover::Never;
        tight.audit_retention_days = 90;
        tight.refused.add_app("com.apple.MobileSMS", "Messages");
        write_disk(&store, &tight, 5);
        assert_eq!(store.poll(), PollOutcome::Applied);
        (path, key)
    }

    fn assert_tight(store: &SettingsStore) {
        let e = store.effective();
        assert_eq!(e.approval, Approval::AskEveryTime);
        assert_eq!(e.takeover, Takeover::Never);
        assert_eq!(e.audit_retention_days, 90);
        assert!(store.check(&target("com.apple.MobileSMS")).is_some());
    }

    #[test]
    fn a_baseline_deleted_while_the_app_was_down_is_not_a_first_launch() {
        // Deleted with its seal, settings.json loosened to the defaults.
        let (path, key) = tightened("settings-nobaseline");
        fs::remove_file(baseline_path(&path)).unwrap();
        fs::remove_file(seal_path(&path)).unwrap();
        fs::write(
            &path,
            serde_json::to_vec_pretty(&Settings::default()).unwrap(),
        )
        .unwrap();
        // The keychain secret already existed: a baseline must be there.
        let (store, _) =
            SettingsStore::open_expecting(path.clone(), key.clone(), BaselineExpected(true));
        assert!(store.unsealed_baseline(), "said so in the menu");
        drop(store);
        // The seal file left behind tells the same, even without the marker.
        let (path, key) = tightened("settings-nobaseline-seal");
        fs::remove_file(baseline_path(&path)).unwrap();
        let (store, _) = SettingsStore::open_sealed(path.clone(), key.clone());
        assert!(store.unsealed_baseline());
        assert_tight(&store);
        drop(store);
        // Both files deleted too: still not taken for a first launch.
        let (path, key) = tightened("settings-nothing");
        fs::remove_file(&path).unwrap();
        fs::remove_file(baseline_path(&path)).unwrap();
        fs::remove_file(seal_path(&path)).unwrap();
        let (store, loaded) =
            SettingsStore::open_expecting(path.clone(), key, BaselineExpected(true));
        assert_eq!(loaded, Loaded::Restored, "no onboarding as if new");
        assert!(store.unsealed_baseline());
        assert!(path.exists());
        // A real first start (the secret made just now) is a first launch.
        let dir = scratch_dir("settings-first");
        let p2 = dir.join("mac-dev").join("settings.json");
        let (store, loaded) =
            SettingsStore::open_expecting(p2, Seal::Key(vec![3u8; 32]), BaselineExpected(false));
        assert_eq!(loaded, Loaded::Created);
        assert!(!store.unsealed_baseline());
    }

    #[test]
    fn apply_confirms_only_the_edit_the_panel_showed() {
        let store = open_scratch("settings-swap");
        let mut mild = store.effective();
        mild.audit_retention_days -= 1;
        write_disk(&store, &mild, 5);
        assert!(matches!(store.poll(), PollOutcome::Held(_)));
        let shown = store.held().unwrap();
        assert_eq!(shown.reasons, ["keeps the audit 29 days instead of 30"]);
        // The file is rewritten while the panel is open.
        let mut worse = mild.clone();
        worse
            .refused
            .remove_app("com.apple.keychainaccess")
            .unwrap();
        write_disk(&store, &worse, 9);
        assert!(matches!(store.poll(), PollOutcome::Held(_)));
        let now = store.held().unwrap();
        assert_ne!(now.generation, shown.generation);
        // Apply on the old panel changes nothing.
        assert!(!store.confirm_held(shown.generation));
        assert!(store.check(&target("com.apple.keychainaccess")).is_some());
        assert_eq!(store.held(), Some(now.clone()));
        // A panel showing the new edit can confirm it.
        assert!(store.confirm_held(now.generation));
        assert!(store.check(&target("com.apple.keychainaccess")).is_none());
    }

    #[test]
    fn deleting_the_file_keeps_the_confirmed_settings() {
        let dir = scratch_dir("settings-deleted");
        let path = dir.join("mac-dev").join("settings.json");
        let key = Seal::Key(vec![9u8; 32]);
        let (store, loaded) = SettingsStore::open_sealed(path.clone(), key.clone());
        assert_eq!(loaded, Loaded::Created);
        // The person tightens: take-over never, ask every time, one app added.
        let mut strict = store.effective();
        strict.takeover = Takeover::Never;
        strict.approval = Approval::AskEveryTime;
        strict.refused.add_app("com.example.vault", "Vault");
        write_disk(&store, &strict, 5);
        assert_eq!(store.poll(), PollOutcome::Applied);
        drop(store);
        // An agent deletes the file and makes the app restart.
        fs::remove_file(&path).unwrap();
        let (store, loaded) = SettingsStore::open_sealed(path.clone(), key.clone());
        assert_eq!(loaded, Loaded::Restored);
        let s = store.effective();
        assert_eq!(s.takeover, Takeover::Never);
        assert_eq!(s.approval, Approval::AskEveryTime);
        assert!(store.check(&target("com.example.vault")).is_some());
        // The file is written back from the baseline.
        let back: Settings = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, s);
        drop(store);
        // With a baseline whose seal fails, the defaults apply, still not
        // as a first launch.
        fs::remove_file(&path).unwrap();
        fs::write(seal_path(&path), "00".repeat(32)).unwrap();
        let (store, loaded) = SettingsStore::open_sealed(path, key);
        assert_eq!(loaded, Loaded::Restored);
        assert!(store.unsealed_baseline());
        assert_eq!(store.effective(), Settings::default());
    }

    #[test]
    fn the_m4_settings_default_strict_and_loosening_them_is_held() {
        let a = Settings::default();
        assert_eq!(a.ask_memory, AskMemory::ThisSession);
        assert_eq!(a.password_fields, PasswordFields::Never);
        assert_eq!(a.client_admission, ClientAdmission::Admit);
        // A file from before M4 reads as the defaults (once migrated).
        let old: Settings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(old.migrated(), a);
        let mut loose = a.clone();
        loose.ask_memory = AskMemory::UntilRevoked;
        loose.password_fields = PasswordFields::AllowTyping;
        assert_eq!(loosening(&a, &loose).len(), 2);
        let t = tighten_only(&a, &loose);
        assert_eq!(t.ask_memory, AskMemory::ThisSession);
        assert_eq!(t.password_fields, PasswordFields::Never);
        let mut asking = a.clone();
        asking.client_admission = ClientAdmission::AskOncePerProgram;
        assert!(loosening(&a, &asking).is_empty(), "asking is tighter");
        assert_eq!(loosening(&asking, &a).len(), 1);
        let json = serde_json::to_value(&loose).unwrap();
        assert_eq!(json["password_fields"], "allow_typing");
        assert_eq!(json["ask_memory"], "until_revoked");
        assert_eq!(json["takeover"], "never");
    }

    #[test]
    fn a_page_proposal_applies_tightening_and_holds_loosening() {
        use fm_proto::handler::Refusals;
        let store = open_scratch("settings-propose");
        let mut tight = store.effective();
        tight.approval = Approval::AskOncePerApp;
        tight.refused.add_app("com.example.vault", "Vault");
        assert_eq!(store.propose(tight.clone()).unwrap(), Proposed::Applied);
        assert_eq!(store.propose(tight.clone()).unwrap(), Proposed::Unchanged);
        assert_eq!(store.takeover_gate(), Takeover::Never);
        assert!(store.check(&target("com.example.vault")).is_some());
        let on_disk: Settings =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(on_disk, tight);
        assert_eq!(store.poll(), PollOutcome::Unchanged, "our own write");
        // Loosening: held, nothing looser applies, the file keeps the
        // settings in force.
        let mut loose = tight.clone();
        loose.approval = Approval::Automatic;
        loose.password_fields = PasswordFields::AllowTyping;
        loose.refused.remove_app("com.example.vault").unwrap();
        let Proposed::Held(reasons) = store.propose(loose.clone()).unwrap() else {
            panic!()
        };
        assert_eq!(reasons.len(), 3, "{reasons:?}");
        assert_eq!(store.effective().approval, Approval::AskOncePerApp);
        assert!(!store.password_typing_allowed());
        let on_disk: Settings =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(on_disk, tight);
        // Confirmed in the native panel: applied and written.
        assert!(confirm(&store));
        assert!(store.password_typing_allowed());
        let on_disk: Settings =
            serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
        assert_eq!(on_disk, loose);
        assert_eq!(store.poll(), PollOutcome::Unchanged);
    }

    #[test]
    fn the_audit_is_kept_at_least_the_floor() {
        let s = Settings {
            audit_retention_days: 0,
            ..Settings::default()
        };
        assert_eq!(s.retention_days(), MIN_RETENTION_DAYS);
        assert_eq!(Settings::default().retention_days(), RETENTION_DAYS);
    }
}
