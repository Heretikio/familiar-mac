//! The Activity window (DESIGN 12, 13, 19.6): a read-only local web page,
//! `Resources/web/activity.html`, in a WKWebView with read access limited to
//! `Resources/web/`, like onboarding. No HTTP server, no port. The logic is
//! in [`crate::activity`]; this file renders and wires: it opens the window,
//! hands page messages to the logic, pushes the state once a second while the
//! window is visible (the live tail), reveals a session folder in Finder and
//! puts text on the clipboard.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSPasteboard, NSPasteboardTypeString, NSWindow, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView,
    WKWebViewConfiguration,
};

use fm_proto::audit_view::TimeStyle;

use crate::activity::{Activity, ActivityEffect, parse_message};
use crate::onboarding::HidPersonCheck;

use super::onboarding_window::{HANDLER_NAME, navigation_allowed};

/// The page file inside the web folder.
pub const PAGE: &str = "activity.html";

pub struct NavIvars {
    web_dir: PathBuf,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMActivityNavigationDelegate"]
    #[ivars = NavIvars]
    pub struct NavDelegate;

    unsafe impl NSObjectProtocol for NavDelegate {}

    unsafe impl WKNavigationDelegate for NavDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _web: &WKWebView,
            action: &WKNavigationAction,
            decision: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: plain property reads on a valid navigation action.
            let url = unsafe { action.request() }.URL();
            let (is_file, path) = match &url {
                Some(u) => (u.isFileURL(), u.path().map(|p| p.to_string())),
                None => (false, None),
            };
            let ok = navigation_allowed(is_file, path.as_deref(), &self.ivars().web_dir);
            if !ok {
                let shown = url
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                super::log(&format!("activity: navigation to {shown:?} cancelled"));
            }
            decision.call((if ok {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web: &WKWebView, _nav: Option<&WKNavigation>) {
            super::with_ctl(|c| c.activity.push(true));
        }
    }
);

impl NavDelegate {
    fn new(mtm: MainThreadMarker, web_dir: PathBuf) -> Retained<NavDelegate> {
        let this = Self::alloc(mtm).set_ivars(NavIvars { web_dir });
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMActivityMessageHandler"]
    pub struct MessageHandler;

    unsafe impl NSObjectProtocol for MessageHandler {}

    unsafe impl WKScriptMessageHandler for MessageHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _c: &WKUserContentController, m: &WKScriptMessage) {
            // SAFETY: the body of a valid script message.
            let body = unsafe { m.body() };
            let text = body
                .downcast_ref::<NSString>()
                .map(|s| s.to_string())
                .unwrap_or_default();
            super::with_ctl(|c| c.activity.on_page_message(&text));
        }
    }
);

impl MessageHandler {
    fn new(mtm: MainThreadMarker) -> Retained<MessageHandler> {
        // SAFETY: NSObject's init.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

/// The open window.
struct Win {
    window: Retained<NSWindow>,
    web: Retained<WKWebView>,
    // The web view holds its navigation delegate weakly.
    _nav: Retained<NavDelegate>,
}

impl Win {
    fn open(mtm: MainThreadMarker, web_dir: &Path, title: &str) -> Result<Win, String> {
        let web_dir = web_dir
            .canonicalize()
            .map_err(|e| format!("{}: {e}", web_dir.display()))?;
        let page = web_dir.join(PAGE);
        if !page.is_file() {
            return Err(format!("{} is missing", page.display()));
        }
        let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(980.0, 640.0));
        // SAFETY: standard window construction on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we keep our own reference; AppKit must not release on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        window.setMinSize(CGSize::new(640.0, 400.0));
        // SAFETY: WebKit configuration and view construction on the main thread.
        let web = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            let ucc = config.userContentController();
            let handler = MessageHandler::new(mtm);
            ucc.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*handler),
                &NSString::from_str(HANDLER_NAME),
            );
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &config)
        };
        let nav = NavDelegate::new(mtm, web_dir.clone());
        // SAFETY: the delegate outlives the view (kept in this struct).
        unsafe { web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*nav))) };
        window.setContentView(Some(&web));
        let page_url = NSURL::fileURLWithPath(&NSString::from_str(&page.to_string_lossy()));
        let dir_url = NSURL::fileURLWithPath_isDirectory(
            &NSString::from_str(&web_dir.to_string_lossy()),
            true,
        );
        // SAFETY: valid file URLs; read access limited to the web folder.
        let _ = unsafe { web.loadFileURL_allowingReadAccessToURL(&page_url, &dir_url) };
        window.center();
        super::unhide_for_window(mtm);
        window.orderFrontRegardless();
        Ok(Win {
            window,
            web,
            _nav: nav,
        })
    }

    fn eval(&self, script: &str) {
        // SAFETY: a plain script string; no completion handler.
        unsafe {
            self.web
                .evaluateJavaScript_completionHandler(&NSString::from_str(script), None)
        };
    }
}

/// The Activity window and its logic, owned by the main-thread controller.
pub struct ActivityCtl {
    mtm: MainThreadMarker,
    web_dir: Option<PathBuf>,
    title: String,
    win: RefCell<Option<Win>>,
    logic: RefCell<Activity>,
}

impl ActivityCtl {
    pub fn new(
        mtm: MainThreadMarker,
        web_dir: Option<PathBuf>,
        audit_root: PathBuf,
        app_name: &str,
    ) -> ActivityCtl {
        ActivityCtl {
            mtm,
            web_dir,
            title: format!("{app_name}: Activity"),
            win: RefCell::new(None),
            logic: RefCell::new(Activity::new(
                audit_root,
                TimeStyle::Local,
                Arc::new(HidPersonCheck),
            )),
        }
    }

    /// Opens the window, or brings the open one forward.
    pub fn show(&self) {
        if let Some(w) = self.win.borrow().as_ref() {
            super::unhide_for_window(self.mtm);
            w.window.orderFrontRegardless();
            self.push(true);
            return;
        }
        let Some(dir) = &self.web_dir else {
            super::log("activity: no web folder found");
            return;
        };
        match Win::open(self.mtm, dir, &self.title) {
            Ok(w) => {
                super::log("activity: window opened");
                *self.win.borrow_mut() = Some(w);
            }
            Err(e) => super::log(&format!("activity: cannot open: {e}")),
        }
    }

    fn visible(&self) -> bool {
        self.win
            .borrow()
            .as_ref()
            .is_some_and(|w| w.window.isVisible())
    }

    /// Pushes the state when it changed (or always with `force`), while the
    /// window is visible. Called once a second by the ticker: the live tail.
    pub fn push(&self, force: bool) {
        if !self.visible() {
            return;
        }
        let script = self.logic.borrow_mut().refresh_script(force);
        if let (Some(s), Some(w)) = (script, self.win.borrow().as_ref()) {
            w.eval(&s);
        }
    }

    pub fn on_page_message(&self, body: &str) {
        let msg = match parse_message(body) {
            Ok(m) => m,
            Err(e) => {
                super::log(&format!("activity: {e}"));
                return;
            }
        };
        let key = self
            .win
            .borrow()
            .as_ref()
            .is_some_and(|w| w.window.isKeyWindow());
        let effect = self.logic.borrow_mut().handle(msg, key);
        match effect {
            ActivityEffect::PushState => {}
            ActivityEffect::Reveal(dir) => {
                let url = NSURL::fileURLWithPath_isDirectory(
                    &NSString::from_str(&dir.to_string_lossy()),
                    true,
                );
                NSWorkspace::sharedWorkspace()
                    .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
                super::log(&format!("activity: revealed {}", dir.display()));
            }
            ActivityEffect::Copy(text) => {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                // SAFETY: a valid pasteboard type constant from AppKit.
                let ok = pb.setString_forType(&NSString::from_str(&text), unsafe {
                    NSPasteboardTypeString
                });
                super::log(&format!(
                    "activity: copied a session as text ({} bytes, {})",
                    text.len(),
                    if ok {
                        "ok"
                    } else {
                        "refused by the pasteboard"
                    }
                ));
            }
            ActivityEffect::Ignored(why) => super::log(&format!("activity: {why}")),
        }
        self.push(true);
    }
}
