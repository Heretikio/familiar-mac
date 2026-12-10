//! The onboarding window (DESIGN 3.3, 19.6): an AppKit window with a
//! WKWebView that loads `Resources/web/onboarding.html` from disk with read
//! access limited to `Resources/web/`. No HTTP server, no port. The page
//! carries a content security policy; the navigation delegate cancels every
//! navigation outside the web folder; the page talks to the app only through
//! the `familiar` script message handler.

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView,
    WKWebViewConfiguration,
};

/// The page file inside the web folder.
pub const PAGE: &str = "onboarding.html";
/// The script message handler's name (`window.webkit.messageHandlers.familiar`).
pub const HANDLER_NAME: &str = "familiar";

/// Whether a navigation to `url_path` (a file URL's path) stays inside `web_dir`.
pub fn navigation_allowed(is_file: bool, url_path: Option<&str>, web_dir: &Path) -> bool {
    if !is_file {
        return false;
    }
    let Some(p) = url_path else { return false };
    let p = Path::new(p);
    // No `..` tricks: compare normalized components.
    if p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    p.starts_with(web_dir)
}

pub struct NavIvars {
    web_dir: PathBuf,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMOnboardingNavigationDelegate"]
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
                super::log(&format!("onboarding: navigation to {shown:?} cancelled"));
            }
            decision.call((if ok {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web: &WKWebView, _nav: Option<&WKNavigation>) {
            super::log("onboarding: page loaded");
            super::with_ctl(|c| c.push_onboarding_state());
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
    #[name = "FMOnboardingMessageHandler"]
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
            super::with_ctl(|c| c.on_page_message(&text));
        }
    }
);

impl MessageHandler {
    fn new(mtm: MainThreadMarker) -> Retained<MessageHandler> {
        // SAFETY: NSObject's init.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

/// The open onboarding window.
pub struct OnboardingWindow {
    pub window: Retained<NSWindow>,
    pub web: Retained<WKWebView>,
    // The web view holds its navigation delegate weakly.
    _nav: Retained<NavDelegate>,
}

impl OnboardingWindow {
    /// Builds the window and starts loading the page. Shown without
    /// activating anything (`orderFrontRegardless`).
    pub fn open(
        mtm: MainThreadMarker,
        web_dir: &Path,
        title: &str,
    ) -> Result<OnboardingWindow, String> {
        let page = web_dir.join(PAGE);
        if !page.is_file() {
            return Err(format!("{} is missing", page.display()));
        }
        let web_dir = web_dir
            .canonicalize()
            .map_err(|e| format!("{}: {e}", web_dir.display()))?;
        let page = web_dir.join(PAGE);
        let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(560.0, 560.0));
        // SAFETY: standard window construction on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we keep our own reference; AppKit must not release on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));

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
        Ok(OnboardingWindow {
            window,
            web,
            _nav: nav,
        })
    }

    pub fn is_visible(&self) -> bool {
        self.window.isVisible()
    }

    pub fn is_key(&self) -> bool {
        self.window.isKeyWindow()
    }

    pub fn show(&self) {
        super::unhide_for_window(self.window.mtm());
        self.window.orderFrontRegardless();
    }

    /// Runs `familiarReceive(...)` in the page.
    pub fn eval(&self, script: &str) {
        // SAFETY: a plain script string; no completion handler.
        unsafe {
            self.web
                .evaluateJavaScript_completionHandler(&NSString::from_str(script), None)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_navigation_lock() {
        let dir = Path::new("/Apps/F.app/Contents/Resources/web");
        assert!(navigation_allowed(
            true,
            Some("/Apps/F.app/Contents/Resources/web/onboarding.html"),
            dir
        ));
        assert!(!navigation_allowed(
            true,
            Some("/Apps/F.app/Contents/Resources/web/../tools.json"),
            dir
        ));
        assert!(!navigation_allowed(true, Some("/etc/passwd"), dir));
        assert!(!navigation_allowed(
            false,
            Some("/Apps/F.app/Contents/Resources/web/x.html"),
            dir
        ));
        assert!(!navigation_allowed(true, None, dir));
        assert!(!navigation_allowed(
            true,
            Some("/Apps/F.app/Contents/Resources/webx/a.html"),
            dir
        ));
    }
}
