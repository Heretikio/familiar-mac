//! The web form with a controlled input (DESIGN 15.2); the canvas is in
//! `canvas.rs`. The web page is our own (`crates/fm-fixture/web/`), copied
//! into the bundle's `Resources/web/` by scripts/bundle.sh.

use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_web_kit::{WKWebView, WKWebViewConfiguration};
use serde_json::{Value, json};

use super::classes::WebHandler;
use super::{keep, label, vstack, with};

#[derive(Default)]
pub struct WebState {
    pub view: Option<Retained<WKWebView>>,
    pub loaded: bool,
}

/// Where the web page is: `Contents/Resources/web` next to the executable in
/// the bundle, else the source folder (a `cargo run` build).
pub fn web_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(contents) = exe.parent().and_then(|m| m.parent())
    {
        let d = contents.join("Resources").join("web");
        if d.join("form.html").is_file() {
            return d;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web")
}

pub fn build_web(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let win = super::window(mtm, "Fixture Web Form", "web", 440.0, 320.0);
    let handler = WebHandler::new(mtm);
    keep(&handler);
    let cfg = unsafe { WKWebViewConfiguration::new(mtm) };
    let ucc = unsafe { cfg.userContentController() };
    unsafe {
        ucc.addScriptMessageHandler_name(handler.as_handler(), &NSString::from_str("fixture"))
    };
    let web = unsafe {
        WKWebView::initWithFrame_configuration(
            WKWebView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(420.0, 240.0)),
            &cfg,
        )
    };
    unsafe { web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*handler))) };
    super::set_id(&web, "web.view");
    let dir = web_dir();
    let page = NSURL::fileURLWithPath(&NSString::from_str(
        &dir.join("form.html").to_string_lossy(),
    ));
    let read = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
    unsafe { web.loadFileURL_allowingReadAccessToURL(&page, &read) };
    with(|s| s.web.view = Some(web.clone()));
    let web_view: &NSView = &web;
    let content = vstack(mtm, &[&label(mtm, "Web form (controlled input)"), web_view]);
    win.setContentView(Some(&content));
    win
}

pub fn web_loaded() {
    with(|s| s.web.loaded = true);
    super::log("web", Some("web.page"), Some(json!({ "kind": "loaded" })));
}

/// A message from the page: a JSON string `{"kind": ..., "value": ...}`.
pub fn web_message(body: &str) {
    let v: Value =
        serde_json::from_str(body).unwrap_or_else(|_| json!({ "kind": "raw", "value": body }));
    let control = v
        .get("control")
        .and_then(|c| c.as_str())
        .unwrap_or("web.input")
        .to_string();
    super::log("web", Some(&control), Some(v));
}

/// Runs a script in the page (selftest only); the result is ignored.
pub fn eval(script: &str) {
    let Some(view) = with(|s| s.web.view.clone()) else {
        return;
    };
    unsafe { view.evaluateJavaScript_completionHandler(&NSString::from_str(script), None) };
}
