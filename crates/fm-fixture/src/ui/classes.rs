//! The Objective-C classes the fixture defines (DESIGN 19.7 item 6): one
//! action target that is also the table and outline data source and the
//! dynamic menu's delegate, the recreating table's delegate, and the web
//! form's message handler (the canvas view is in `canvas.rs`). Logic stays in the plain Rust
//! modules; these only forward.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSControlTextEditingDelegate, NSEvent, NSMenu, NSMenuDelegate, NSOutlineView,
    NSOutlineViewDataSource, NSResponder, NSTableColumn, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate, NSText, NSTextView, NSView,
};
use objc2_foundation::{NSInteger, NSObject, NSObjectProtocol, NSRect, NSString};
use objc2_web_kit::{
    WKNavigation, WKNavigationDelegate, WKScriptMessage, WKScriptMessageHandler,
    WKUserContentController, WKWebView,
};

use super::{extras, form, list, menus, sender_id};

define_class!(
    /// Receives every control's action and serves the tables and menus.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMFixtureTarget"]
    pub struct Target;

    impl Target {
        #[unsafe(method(fmAction:))]
        fn fm_action(&self, sender: Option<&AnyObject>) {
            if let Some(id) = sender_id(sender) {
                super::dispatch(&id, self.mtm());
            }
        }
    }

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSTableViewDataSource for Target {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn rows(&self, table: &NSTableView) -> NSInteger {
            list::row_count(&table_id(table)) as NSInteger
        }

        #[unsafe(method_id(tableView:objectValueForTableColumn:row:))]
        fn value(
            &self,
            table: &NSTableView,
            column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<AnyObject>> {
            let col = column.map(|c| c.identifier().to_string()).unwrap_or_default();
            list::cell_text(&table_id(table), &col, row as usize)
                .map(|text| Retained::into_super(Retained::into_super(NSString::from_str(&text))))
        }
    }

    unsafe impl NSOutlineViewDataSource for Target {
        #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
        fn children(&self, _o: &NSOutlineView, item: Option<&AnyObject>) -> NSInteger {
            list::outline_children(item) as NSInteger
        }

        #[unsafe(method_id(outlineView:child:ofItem:))]
        fn child(
            &self,
            _o: &NSOutlineView,
            index: NSInteger,
            item: Option<&AnyObject>,
        ) -> Retained<AnyObject> {
            list::outline_child(item, index as usize)
        }

        #[unsafe(method(outlineView:isItemExpandable:))]
        fn expandable(&self, _o: &NSOutlineView, item: &AnyObject) -> bool {
            list::outline_children(Some(item)) > 0
        }

        #[unsafe(method_id(outlineView:objectValueForTableColumn:byItem:))]
        fn outline_value(
            &self,
            _o: &NSOutlineView,
            _c: Option<&NSTableColumn>,
            item: Option<&AnyObject>,
        ) -> Option<Retained<AnyObject>> {
            item.map(|i| {
                let s = NSString::from_str(&super::describe(i));
                Retained::into_super(Retained::into_super(s))
            })
        }
    }

    unsafe impl NSMenuDelegate for Target {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            menus::rebuild_dynamic(menu, self.mtm());
        }
    }
);

impl Target {
    pub fn new(mtm: MainThreadMarker) -> Retained<Target> {
        unsafe { msg_send![Target::alloc(mtm), init] }
    }
}

/// A table's identifier (`list.table`, `list.live`).
pub fn table_id(t: &NSTableView) -> String {
    super::sender_id(Some(t)).unwrap_or_default()
}

define_class!(
    /// Delegate of the recreating table (DESIGN 19.7 item 11): it builds a
    /// new row view every time AppKit asks, never reusing one, so a reload
    /// recreates every AX element of the rows the way SwiftUI lists do.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMFixtureLiveDelegate"]
    pub struct LiveDelegate;

    unsafe impl NSObjectProtocol for LiveDelegate {}

    unsafe impl NSControlTextEditingDelegate for LiveDelegate {}

    unsafe impl NSTableViewDelegate for LiveDelegate {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for(
            &self,
            _t: &NSTableView,
            _c: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<NSView>> {
            Some(list::fresh_row_view(row as usize, self.mtm()))
        }
    }
);

impl LiveDelegate {
    pub fn new(mtm: MainThreadMarker) -> Retained<LiveDelegate> {
        unsafe { msg_send![LiveDelegate::alloc(mtm), init] }
    }
}

define_class!(
    /// The Key Log (M2): a text view that logs every keyDown it receives
    /// (key code, characters, modifiers), then handles it as usual.
    #[unsafe(super(NSTextView, NSText, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMFixtureKeyLog"]
    pub struct KeyLog;

    impl KeyLog {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            form::key_down(event);
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }
    }
);

impl KeyLog {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<KeyLog> {
        unsafe { msg_send![KeyLog::alloc(mtm), initWithFrame: frame] }
    }
}

define_class!(
    /// Receives the web form's messages (`window.webkit.messageHandlers.fixture`)
    /// and its load events.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FMFixtureWebHandler"]
    pub struct WebHandler;

    unsafe impl NSObjectProtocol for WebHandler {}

    unsafe impl WKScriptMessageHandler for WebHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _c: &WKUserContentController, m: &WKScriptMessage) {
            let body = unsafe { m.body() };
            extras::web_message(&super::describe(&body));
        }
    }

    unsafe impl WKNavigationDelegate for WebHandler {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _w: &WKWebView, _n: Option<&WKNavigation>) {
            extras::web_loaded();
        }
    }
);

impl WebHandler {
    pub fn new(mtm: MainThreadMarker) -> Retained<WebHandler> {
        unsafe { msg_send![WebHandler::alloc(mtm), init] }
    }

    pub fn as_handler(&self) -> &ProtocolObject<dyn WKScriptMessageHandler> {
        ProtocolObject::from_ref(self)
    }
}
