//! The main thread (DESIGN 13, 19.2): the status item and its menu, the
//! onboarding window, the settings confirmation panel, App Nap, and the stop
//! key. Worker threads reach this side only through [`MainUiSink`], which
//! carries plain [`UiEvent`] values to the main queue. Logic lives in the pure
//! modules ([`crate::menu_model`], [`crate::onboarding`]); this module only
//! renders and wires.

pub mod activity_window;
pub mod approval_panel;
pub mod confirm;
mod first_grant;
pub mod hardware;
pub mod onboarding_window;
pub mod relaunch;
pub mod settings_window;
pub mod takeover_overlay;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBitmapImageRep, NSCellImagePosition, NSEventModifierFlags, NSImage, NSMenu, NSMenuDelegate,
    NSMenuItem, NSStatusBar, NSStatusItem,
};
use objc2_foundation::{
    NSActivityOptions, NSData, NSObject, NSObjectProtocol, NSProcessInfo, NSSize, NSString,
};

use fm_proto::handler::{CallContext, ClientInfo};
use fm_proto::ids::SessionId;
use fm_proto::tools::ToolCall;
use fm_proto::ui::{GrantsState, TestResult};
use fm_proto::wire::HelloKind;

use crate::menu_model::{
    MenuAction, MenuInput, MenuItem, MenuModel, RAVEN_POINTS, RavenImage, STOP_KEY_LABEL,
};
use crate::onboarding::{
    Effect, HidPersonCheck, Onboarding, parse_message, receive_script, state_message,
};
use crate::prompter::LivePrompter;
use crate::state::{AppState, GrantsProbe, UiEvent, UiSink};

use approval_panel::ApprovalPanel;
use confirm::ConfirmPanel;
use onboarding_window::OnboardingWindow;
use settings_window::SettingsWindow;

/// How long the acting icon stays after an action.
const PULSE: Duration = Duration::from_millis(700);

thread_local! {
    static CTL: RefCell<Option<Rc<MainCtl>>> = const { RefCell::new(None) };
}

/// Unhides the app without activating it, so the next window it orders
/// front is on screen: the helper and setup launch it with `open -g -j`,
/// which starts it hidden, and `orderFrontRegardless` alone does not unhide
/// a hidden app (the window would be ordered in but stay off screen).
pub fn unhide_for_window(mtm: MainThreadMarker) {
    objc2_app_kit::NSApplication::sharedApplication(mtm).unhideWithoutActivation();
}

/// Runs `f` with the main-thread controller, if it is installed.
pub fn with_ctl(f: impl FnOnce(&MainCtl)) {
    let c = CTL.with(|c| c.borrow().clone());
    if let Some(c) = c {
        f(&c);
    }
}

/// Logs through the controller's state.
pub fn log(msg: &str) {
    let mut done = false;
    with_ctl(|c| {
        c.state.log.log(msg);
        done = true;
    });
    if !done {
        eprintln!("{msg}");
    }
}

/// Sends UI events to the main queue.
pub struct MainUiSink;

impl UiSink for MainUiSink {
    fn send(&self, ev: UiEvent) {
        dispatch2::DispatchQueue::main().exec_async(move || {
            if MainThreadMarker::new().is_some() {
                with_ctl(|c| c.handle(ev));
            }
        });
    }
}

/// The silent checks of the live app (AXIsProcessTrusted and the Screen
/// Recording preflight; neither prompts nor adds the app to any list).
pub struct LiveGrants;

impl GrantsProbe for LiveGrants {
    fn grants(&self) -> Option<GrantsState> {
        // SAFETY: a read-only status query.
        let accessibility = unsafe { objc2_application_services::AXIsProcessTrusted() };
        let screen_recording = objc2_core_graphics::CGPreflightScreenCaptureAccess();
        Some(GrantsState {
            accessibility,
            screen_recording,
        })
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMAppDelegate"]
    pub struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSMenuDelegate for AppDelegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            with_ctl(|c| c.render());
        }
    }

    impl AppDelegate {
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, sender: &NSMenuItem) {
            let tag = sender.tag();
            with_ctl(|c| c.on_menu(tag));
        }

        #[unsafe(method(confirmApply:))]
        fn confirm_apply(&self, _sender: &AnyObject) {
            with_ctl(|c| c.on_confirm(true));
        }

        #[unsafe(method(confirmKeep:))]
        fn confirm_keep(&self, _sender: &AnyObject) {
            with_ctl(|c| c.on_confirm(false));
        }
    }
);

impl AppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<AppDelegate> {
        // SAFETY: NSObject's init.
        unsafe { msg_send![AppDelegate::alloc(mtm), init] }
    }
}

/// The main-thread controller: AppKit objects and their state.
pub struct MainCtl {
    mtm: MainThreadMarker,
    pub state: Arc<AppState>,
    delegate: Retained<AppDelegate>,
    status_item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    actions: RefCell<Vec<MenuAction>>,
    acting: Cell<bool>,
    pulse: Cell<u64>,
    nap: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>>,
    web_dir: Option<PathBuf>,
    onboarding: RefCell<Option<OnboardingWindow>>,
    logic: Onboarding,
    test: RefCell<Option<TestResult>>,
    confirm: RefCell<Option<ConfirmPanel>>,
    /// The Activity window (M4).
    pub activity: activity_window::ActivityCtl,
    /// The settings window (M4).
    settings_win: RefCell<Option<SettingsWindow>>,
    /// Open approval prompts (M4), oldest first.
    prompts: RefCell<Vec<ApprovalPanel>>,
    /// The take-over lease as last reported, and its indicator.
    takeover: RefCell<Option<fm_proto::handler::TakeoverShown>>,
    overlay: RefCell<Option<takeover_overlay::TakeoverOverlay>>,
}

/// Installs the status item and the controller. Call once on the main thread.
pub fn install(mtm: MainThreadMarker, state: Arc<AppState>, web_dir: Option<PathBuf>) {
    let delegate = AppDelegate::new(mtm);
    let status_item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0);
    let menu = NSMenu::new(mtm);
    menu.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    status_item.setMenu(Some(&menu));
    let activity = activity_window::ActivityCtl::new(
        mtm,
        web_dir.clone(),
        state.audit.root().to_path_buf(),
        state.variant.app_name(),
    );
    let ctl = Rc::new(MainCtl {
        mtm,
        state,
        delegate,
        status_item,
        menu,
        actions: RefCell::new(Vec::new()),
        acting: Cell::new(false),
        pulse: Cell::new(0),
        nap: RefCell::new(None),
        web_dir,
        onboarding: RefCell::new(None),
        logic: Onboarding::new(Arc::new(LivePrompter), Arc::new(HidPersonCheck)),
        test: RefCell::new(None),
        confirm: RefCell::new(None),
        activity,
        settings_win: RefCell::new(None),
        prompts: RefCell::new(Vec::new()),
        takeover: RefCell::new(None),
        overlay: RefCell::new(None),
    });
    CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));
    ctl.render();
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// The menu bar raven as an `NSImage` of [`RAVEN_POINTS`] with its 1x and 2x
/// bitmaps; the caller marks it a template so macOS tints it.
fn raven_image(r: RavenImage, description: &str) -> Option<Retained<NSImage>> {
    let size = NSSize::new(RAVEN_POINTS, RAVEN_POINTS);
    let img = NSImage::initWithSize(NSImage::alloc(), size);
    for bytes in [r.x1, r.x2] {
        let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(bytes))?;
        rep.setSize(size);
        img.addRepresentation(&rep);
    }
    img.setAccessibilityDescription(Some(&ns(description)));
    Some(img)
}

impl MainCtl {
    fn menu_input(&self) -> MenuInput {
        let st = &self.state;
        MenuInput {
            dev: st.variant == fm_proto::paths::Variant::Dev,
            sessions: st.sessions.views(),
            paused: st.is_paused(),
            stop_key_unavailable: st
                .stop_key_unavailable
                .load(std::sync::atomic::Ordering::SeqCst),
            acting: self.acting.get(),
            recent: st.recent(),
            grants: st.grants.grants(),
            launched_wrongly: st.launch.launched_wrongly,
            settings_held: st.settings.held().is_some(),
            settings_unsealed: st.settings.unsealed_baseline(),
            prompts_waiting: st.settings.approvals.waiting(),
            takeover: self
                .takeover
                .borrow()
                .as_ref()
                .map(|t| (t.client.clone(), t.app.clone())),
            version: fm_proto::VERSION.to_string(),
            commit: fm_proto::GIT_COMMIT.map(String::from),
            signer: st.signer.clone(),
        }
    }

    /// Rebuilds the icon and the menu from the model.
    pub fn render(&self) {
        let model = MenuModel::build(&self.menu_input());
        self.set_icon(&model);
        let mtm = self.mtm;
        self.menu.removeAllItems();
        let mut actions = Vec::new();
        let target: &AnyObject = &self.delegate;
        let make = |title: &str, with_action: bool| {
            // SAFETY: a valid selector on the delegate, which outlives the menu.
            unsafe {
                let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &ns(title),
                    with_action.then_some(sel!(menuAction:)),
                    &ns(""),
                );
                if with_action {
                    item.setTarget(Some(target));
                }
                item
            }
        };
        for it in &model.items {
            match it {
                MenuItem::Info(t) => self.menu.addItem(&make(t, false)),
                MenuItem::Action {
                    title,
                    action,
                    hint,
                } => {
                    let item = make(title, true);
                    item.setTag(actions.len() as isize);
                    actions.push(action.clone());
                    if hint.as_deref() == Some(STOP_KEY_LABEL) {
                        item.setKeyEquivalent(&ns("."));
                        item.setKeyEquivalentModifierMask(
                            NSEventModifierFlags::Control
                                | NSEventModifierFlags::Option
                                | NSEventModifierFlags::Command,
                        );
                    }
                    self.menu.addItem(&item);
                }
                MenuItem::Session { title, disconnect } => {
                    let item = make(title, false);
                    let sub = NSMenu::new(mtm);
                    let d = make("Disconnect", true);
                    d.setTag(actions.len() as isize);
                    actions.push(disconnect.clone());
                    sub.addItem(&d);
                    item.setSubmenu(Some(&sub));
                    self.menu.addItem(&item);
                }
                MenuItem::Separator => self.menu.addItem(&NSMenuItem::separatorItem(mtm)),
            }
        }
        *self.actions.borrow_mut() = actions;
    }

    fn set_icon(&self, model: &MenuModel) {
        let Some(button) = self.status_item.button(self.mtm) else {
            return;
        };
        let description = model.icon.description();
        // The raven for Idle and Acting; an SF Symbol for the other states,
        // and as the fallback should the raven fail to load.
        let img = model
            .icon
            .raven()
            .and_then(|r| raven_image(r, description))
            .or_else(|| {
                NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &ns(model.icon.symbol()),
                    Some(&ns(description)),
                )
            });
        if let Some(img) = img {
            img.setTemplate(true);
            button.setImage(Some(&img));
        }
        // Take-over: the mark turns orange (a template image takes the
        // button's tint).
        if model.icon.orange() {
            button.setContentTintColor(Some(&objc2_app_kit::NSColor::systemOrangeColor()));
        } else {
            button.setContentTintColor(None);
        }
        if model.dev_badge {
            button.setTitle(&ns("dev"));
            button.setImagePosition(NSCellImagePosition::ImageLeft);
        }
    }

    /// One UI event from a worker thread.
    pub fn handle(&self, ev: UiEvent) {
        match ev {
            UiEvent::SessionsChanged => {
                self.update_app_nap();
                self.render();
            }
            UiEvent::Acting { .. } => {
                self.acting.set(true);
                let n = self.pulse.get() + 1;
                self.pulse.set(n);
                self.render();
                let ui = self.state.ui.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(PULSE);
                    ui.send(UiEvent::PulseEnd(n));
                });
            }
            UiEvent::PulseEnd(n) => {
                if n == self.pulse.get() {
                    self.acting.set(false);
                    self.render();
                }
            }
            UiEvent::PauseChanged => self.render(),
            UiEvent::SettingsChanged => {
                // Take-over on or off in settings: tools/list follows.
                self.state.sync_takeover_listing();
                self.refresh_confirm();
                self.render();
                self.push_settings_state(None);
            }
            UiEvent::Tick => {
                // Prompts nobody waits for any more close after
                // ANSWER_KEPT even when no further call comes.
                self.state.settings.approvals.prune();
                let open = self
                    .onboarding
                    .borrow()
                    .as_ref()
                    .is_some_and(|w| w.is_visible());
                if open {
                    self.push_onboarding_state();
                }
                self.activity.push(false);
            }
            UiEvent::TestResult(r) => {
                *self.test.borrow_mut() = Some(r);
                self.push_onboarding_state();
            }
            UiEvent::Takeover(shown) => {
                if let Some(o) = self.overlay.borrow_mut().take() {
                    o.close();
                }
                match &shown {
                    Some(s) => {
                        self.state.log.log(&format!(
                            "take-over: {} holds the mouse and keyboard in {}",
                            s.client, s.app
                        ));
                        *self.overlay.borrow_mut() =
                            Some(takeover_overlay::TakeoverOverlay::show(self.mtm, s));
                    }
                    None => self.state.log.log("take-over: ended"),
                }
                *self.takeover.borrow_mut() = shown;
                self.render();
            }
        }
    }

    /// App Nap is held off while any session is connected (DESIGN 4.4).
    fn update_app_nap(&self) {
        let want = self.state.sessions.connected_count() > 0;
        let mut nap = self.nap.borrow_mut();
        let info = NSProcessInfo::processInfo();
        match (want, nap.is_some()) {
            (true, false) => {
                let token = info.beginActivityWithOptions_reason(
                    NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                    &ns("Familiar for Mac is serving agent sessions"),
                );
                *nap = Some(token);
                self.state
                    .log
                    .log("app nap: activity held while sessions are connected");
            }
            (false, true) => {
                if let Some(token) = nap.take() {
                    // SAFETY: the token came from beginActivity on this object.
                    unsafe { info.endActivity(&token) };
                }
                self.state.log.log("app nap: activity released");
            }
            _ => {}
        }
    }

    fn on_menu(&self, tag: isize) {
        let action = self.actions.borrow().get(tag as usize).cloned();
        let Some(action) = action else { return };
        let st = &self.state;
        match action {
            MenuAction::Disconnect(id) => {
                let n = st.sessions.disconnect(&id);
                st.log.log(&format!(
                    "menu: disconnected session {id} ({n} connection(s))"
                ));
            }
            MenuAction::TogglePause => st.set_paused(!st.is_paused()),
            MenuAction::FixPermissions => self.show_onboarding(),
            MenuAction::ReviewSettings => self.show_confirm(),
            MenuAction::ShowActivity => self.activity.show(),
            MenuAction::OpenSettings => self.show_settings(),
            MenuAction::Quit => {
                st.log.log("menu: quit");
                st.begin_quit();
            }
        }
    }

    /// The stop key: pause all agents.
    pub fn on_stop_key(&self) {
        self.state.log.log("hotkey: stop key pressed");
        self.state.set_paused(true);
    }

    pub fn show_onboarding(&self) {
        if let Some(w) = self.onboarding.borrow().as_ref() {
            w.show();
            return;
        }
        let Some(dir) = &self.web_dir else {
            self.state.log.log("onboarding: no web folder found");
            return;
        };
        match OnboardingWindow::open(
            self.mtm,
            dir,
            &format!("{}: set up permissions", self.state.variant.app_name()),
        ) {
            Ok(w) => {
                self.state.log.log("onboarding: window opened");
                *self.onboarding.borrow_mut() = Some(w);
            }
            Err(e) => self.state.log.log(&format!("onboarding: cannot open: {e}")),
        }
    }

    pub fn push_onboarding_state(&self) {
        let g = self.onboarding.borrow();
        let Some(w) = g.as_ref() else { return };
        let grants = self.state.grants.grants().unwrap_or_default();
        let restart = self.logic.restart_needed(&grants);
        let msg = state_message(
            grants,
            self.state.launch.responsibility.clone(),
            self.test.borrow().clone(),
            restart,
        );
        w.eval(&receive_script(&msg));
    }

    pub fn on_page_message(&self, body: &str) {
        let msg = match parse_message(body) {
            Ok(m) => m,
            Err(e) => {
                self.state.log.log(&format!("onboarding: {e}"));
                return;
            }
        };
        let key = self
            .onboarding
            .borrow()
            .as_ref()
            .is_some_and(|w| w.is_key());
        match self.logic.handle(msg, key) {
            Effect::PushState => self.push_onboarding_state(),
            Effect::Prompted(g) => {
                self.state
                    .log
                    .log(&format!("onboarding: {g:?} prompt shown and pane opened"));
                self.push_onboarding_state();
            }
            Effect::OpenedPane(g) => self
                .state
                .log
                .log(&format!("onboarding: {g:?} pane opened")),
            Effect::Ignored(why) => self.state.log.log(&format!("onboarding: {why}")),
            Effect::RunTest => self.run_test(),
            Effect::Relaunch => self.restart(),
        }
    }

    /// The Test row: read Finder's menu bar through the engine, off the main thread.
    fn run_test(&self) {
        let st = self.state.clone();
        std::thread::spawn(move || {
            let client = Arc::new(ClientInfo::named(
                "Familiar for Mac onboarding",
                HelloKind::Cli,
            ));
            let session = SessionId::new("onboarding").expect("a valid id");
            let ctx = CallContext::new(session, client);
            let r = match ToolCall::parse("mac_menu_list", serde_json::json!({"app": "Finder"})) {
                Ok(call) => {
                    let out = st.engine.run(&ctx, &call).output;
                    let first: Vec<&str> = out.text.lines().take(3).collect();
                    TestResult {
                        ok: !out.is_error,
                        detail: crate::redact::cut(&first.join(" "), 200),
                    }
                }
                Err(e) => TestResult {
                    ok: false,
                    detail: e.render(),
                },
            };
            st.log.log(&format!(
                "onboarding: test {}: {}",
                if r.ok { "ok" } else { "failed" },
                r.detail
            ));
            st.ui.send(UiEvent::TestResult(r));
        });
    }

    /// "Restart Familiar": hand the socket to a new instance and exit. On
    /// failure this instance keeps serving and the menu says what failed.
    fn restart(&self) {
        let st = &self.state;
        let Some(bundle) = relaunch::own_bundle() else {
            st.log.log("restart: not running from a bundle");
            self.restart_failed("Familiar for Mac is not running from its app bundle");
            return;
        };
        let args: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| a != crate::responsibility::RELAUNCH_MARKER)
            .collect();
        static RESTARTING: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if RESTARTING.swap(true, Ordering::SeqCst) {
            st.log.log("restart: already under way");
            return;
        }
        // Off the main thread: LaunchServices may take up to 10 s to answer,
        // and the menu and windows must keep working meanwhile.
        let st = st.clone();
        std::thread::spawn(move || {
            let r = crate::server::hand_over(&st, || {
                relaunch::open_new_instance(
                    &bundle,
                    &args,
                    &relaunch::passed_env(),
                    Duration::from_secs(10),
                )
                .map(|pid| st.log.log(&format!("restart: new instance pid {pid}")))
                .map_err(|e| e.to_string())
            });
            match r {
                Ok(()) => {
                    st.log.log("restart: exiting");
                    std::process::exit(0);
                }
                Err(e) => {
                    st.log.log(&format!("restart: failed: {e}"));
                    st.set_recent(format!("Restart failed: {e}; still running"));
                    RESTARTING.store(false, Ordering::SeqCst);
                    st.ui.send(UiEvent::SessionsChanged);
                }
            }
        });
    }

    /// Shows a failed restart on the Recent line.
    fn restart_failed(&self, why: &str) {
        self.state
            .set_recent(format!("Restart failed: {why}; still running"));
        self.render();
    }

    fn show_confirm(&self) {
        let Some(held) = self.state.settings.held() else {
            return;
        };
        if let Some(p) = self.confirm.borrow_mut().take() {
            p.close();
        }
        let panel = ConfirmPanel::open(
            self.mtm,
            &format!("{}: settings change", self.state.variant.app_name()),
            &held.reasons,
            held.generation,
            &self.delegate,
            sel!(confirmApply:),
            sel!(confirmKeep:),
        );
        *self.confirm.borrow_mut() = Some(panel);
    }

    /// Keeps an open confirmation panel true to the held edit: closed when
    /// nothing is held any more, rebuilt when a newer edit replaced it.
    fn refresh_confirm(&self) {
        let shown = self.confirm.borrow().as_ref().map(|p| p.generation);
        let Some(shown) = shown else { return };
        match self.state.settings.held() {
            Some(h) if h.generation == shown => {}
            Some(_) => self.show_confirm(),
            None => {
                if let Some(p) = self.confirm.borrow_mut().take() {
                    p.close();
                }
            }
        }
    }

    fn on_confirm(&self, apply: bool) {
        let st = &self.state;
        if apply {
            let from_person = self
                .confirm
                .borrow()
                .as_ref()
                .is_some_and(|p| hardware::current_event_from_person_on(self.mtm, &p.apply));
            if !from_person {
                st.log.log(
                    "confirm: Apply ignored: not a mouse click or key press from the hardware",
                );
                return;
            }
            let shown = self.confirm.borrow().as_ref().map(|p| p.generation);
            if shown.is_some_and(|g| st.settings.confirm_held(g)) {
                st.log
                    .log("settings: held change applied after confirmation");
            } else if st.settings.held().is_some() {
                // The file changed again after the panel opened: what is
                // held now is not what the person read. Show the new one.
                st.log.log(
                    "settings: Apply ignored: the held change was replaced after the panel opened",
                );
                self.show_confirm();
                self.render();
                return;
            }
        } else if let Err(e) = st.settings.reject_held() {
            st.log
                .log(&format!("settings: cannot rewrite the file: {e}"));
        } else {
            st.log.log("settings: held change dropped; file rewritten");
        }
        if let Some(p) = self.confirm.borrow_mut().take() {
            p.close();
        }
        // A confirmed take-over setting lists or hides its parameters.
        st.sync_takeover_listing();
        self.render();
        self.push_settings_state(None);
    }

    /// The settings window (M4): a local web page that only proposes.
    pub fn show_settings(&self) {
        let reopened = match self.settings_win.borrow().as_ref() {
            Some(w) => {
                w.show();
                true
            }
            None => false,
        };
        if reopened {
            // Pushes made while it was closed were dropped, and the page
            // proposes its whole form: give it the settings in force now,
            // so its next change does not undo changes made meanwhile.
            self.push_settings_state(None);
            return;
        }
        let Some(dir) = &self.web_dir else {
            self.state.log.log("settings: no web folder found");
            return;
        };
        match SettingsWindow::open(
            self.mtm,
            dir,
            &format!("{}: settings", self.state.variant.app_name()),
        ) {
            Ok(w) => {
                self.state.log.log("settings: window opened");
                *self.settings_win.borrow_mut() = Some(w);
            }
            Err(e) => self.state.log.log(&format!("settings: cannot open: {e}")),
        }
    }

    /// Pushes the settings state to the page, when its window is open.
    pub fn push_settings_state(&self, notice: Option<String>) {
        let g = self.settings_win.borrow();
        let Some(w) = g.as_ref().filter(|w| w.is_visible()) else {
            return;
        };
        let msg =
            fm_core::settings_page::state_message(&self.state.settings, running_apps(), notice);
        w.eval(&fm_core::settings_page::receive_script(&msg));
    }

    pub fn on_settings_message(&self, body: &str) {
        use fm_core::settings_page::{HELD_NOTICE, PageEffect, handle, parse_message};
        let msg = match parse_message(body) {
            Ok(m) => m,
            Err(e) => {
                self.state.log.log(&format!("settings: {e}"));
                return;
            }
        };
        match handle(&self.state.settings, msg) {
            PageEffect::Push(notice) => {
                if let Some(n) = &notice {
                    self.state.log.log(&format!("settings: {n}"));
                }
                // A change applied from the page (take-over turned off,
                // say): tools/list follows.
                self.state.sync_takeover_listing();
                self.push_settings_state(notice);
                self.render();
            }
            PageEffect::Confirm => {
                self.state
                    .log
                    .log("settings: a loosening change from the page waits for the panel");
                self.render();
                self.show_confirm();
                self.push_settings_state(Some(HELD_NOTICE.into()));
            }
        }
    }

    /// Shows approval prompt `id` under the menu bar icon (M4).
    pub fn show_prompt(&self, id: u64, req: &fm_proto::approval::ApprovalRequest) {
        if self.prompts.borrow().iter().any(|p| p.id == id) {
            return;
        }
        let n = self.prompts.borrow().len();
        // Under the menu bar icon, kept on its screen (the Allow buttons
        // sit on the panel's right edge).
        let top_left = self
            .status_item
            .button(self.mtm)
            .and_then(|b| b.window())
            .map(|w| {
                let visible = w.screen().map(|s| s.visibleFrame());
                approval_panel::prompt_top_left(w.frame(), visible, n)
            });
        let panel = ApprovalPanel::open(
            self.mtm,
            id,
            &format!("{}: allow?", self.state.variant.app_name()),
            req,
            top_left,
        );
        self.state.log.log(&format!(
            "approval: prompt {id} shown: {}",
            req.text().lines().next().unwrap_or("")
        ));
        self.prompts.borrow_mut().push(panel);
        self.render();
    }

    /// Closes prompt `id` (answered, or withdrawn).
    pub fn close_prompt(&self, id: u64) {
        let mut g = self.prompts.borrow_mut();
        if let Some(i) = g.iter().position(|p| p.id == id) {
            g.remove(i).close();
        }
        drop(g);
        self.render();
    }

    /// A button of prompt `id` was used. Allowing needs a fresh hardware
    /// event on that very button (DESIGN 11.5); Deny needs nothing.
    pub fn on_prompt(
        &self,
        id: u64,
        answer: fm_proto::approval::ApprovalAnswer,
        sender: &objc2_app_kit::NSButton,
    ) {
        use fm_proto::approval::ApprovalAnswer;
        if answer != ApprovalAnswer::Deny {
            let from_person = self.prompts.borrow().iter().any(|p| {
                p.id == id
                    && p.approving_button(sender)
                        .is_some_and(|b| hardware::current_event_from_person_on(self.mtm, b))
            });
            if !from_person {
                self.state.log.log(&format!(
                    "approval: prompt {id}: allow ignored: not a mouse click or key press from the hardware"
                ));
                return;
            }
        }
        let known = self.state.settings.approvals.answer(id, answer);
        self.state.log.log(&format!(
            "approval: prompt {id}: {answer:?}{}",
            if known { "" } else { " (no longer waiting)" }
        ));
        self.close_prompt(id);
    }
}

/// Running regular apps with a bundle id, for "add to the refused list".
fn running_apps() -> Vec<fm_core::settings_page::RunningEntry> {
    use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};
    let mut v: Vec<fm_core::settings_page::RunningEntry> = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|a| {
            !a.isTerminated() && a.activationPolicy() == NSApplicationActivationPolicy::Regular
        })
        .filter_map(|a| {
            let id = a.bundleIdentifier()?.to_string();
            let name = a
                .localizedName()
                .map(|n| n.to_string())
                .unwrap_or_else(|| id.clone());
            Some(fm_core::settings_page::RunningEntry {
                name,
                bundle_id: id,
            })
        })
        .collect();
    v.sort_by_key(|e| e.name.to_lowercase());
    v.dedup_by(|a, b| a.bundle_id == b.bundle_id);
    v
}

/// Ticks once a second (onboarding state refresh).
pub fn start_ticker(state: Arc<AppState>) {
    std::thread::spawn(move || {
        while !state.quitting.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(1));
            state.ui.send(UiEvent::Tick);
        }
    });
}
