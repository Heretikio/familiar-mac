//! The stop key, Control-Option-Command-period (DESIGN 8.2), through a
//! hand-written binding of Carbon's `RegisterEventHotKey` (not in
//! objc2-carbon 0.3.2). A Carbon hot key needs no grant; no NSEvent global
//! key monitor is used. Registered on the main thread; the handler runs there.

use std::ffi::c_void;
use std::sync::OnceLock;

/// `kVK_ANSI_Period`.
pub const KEY_PERIOD: u32 = 0x2F;
/// `cmdKey`, `optionKey`, `controlKey`.
pub const CMD_KEY: u32 = 1 << 8;
pub const OPTION_KEY: u32 = 1 << 11;
pub const CONTROL_KEY: u32 = 1 << 12;
/// Control-Option-Command.
pub const STOP_MODIFIERS: u32 = CONTROL_KEY | OPTION_KEY | CMD_KEY;

/// A four-character code as Carbon writes it ('keyb').
pub const fn four_cc(s: &[u8; 4]) -> u32 {
    ((s[0] as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32
}

pub const EVENT_CLASS_KEYBOARD: u32 = four_cc(b"keyb");
pub const EVENT_HOT_KEY_PRESSED: u32 = 5;
/// Our hot key's signature ('FMac').
pub const SIGNATURE: u32 = four_cc(b"FMac");

#[repr(C)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

type EventHandlerProc = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn RegisterEventHotKey(
        key_code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: EventHandlerProc,
        num_types: u32,
        list: *const EventTypeSpec,
        user_data: *mut c_void,
        out_ref: *mut *mut c_void,
    ) -> i32;
}

static ON_PRESS: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

unsafe extern "C" fn handler(_call: *mut c_void, _event: *mut c_void, _user: *mut c_void) -> i32 {
    // A panic must not cross into Carbon.
    let _ = std::panic::catch_unwind(|| {
        if let Some(f) = ON_PRESS.get() {
            f();
        }
    });
    0
}

/// What registering returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registered {
    /// `InstallEventHandler` status (0 is noErr).
    pub handler_status: i32,
    /// `RegisterEventHotKey` status (0 is noErr).
    pub hotkey_status: i32,
}

impl Registered {
    pub fn ok(&self) -> bool {
        self.handler_status == 0 && self.hotkey_status == 0
    }
}

/// Registers the stop key; `on_press` runs on the main thread when it is
/// pressed. Call once, on the main thread, before the run loop starts.
pub fn register_stop_key(
    _mtm: objc2::MainThreadMarker,
    on_press: Box<dyn Fn() + Send + Sync>,
) -> Registered {
    let _ = ON_PRESS.set(on_press);
    let spec = EventTypeSpec {
        event_class: EVENT_CLASS_KEYBOARD,
        event_kind: EVENT_HOT_KEY_PRESSED,
    };
    let mut handler_ref: *mut c_void = std::ptr::null_mut();
    let mut hotkey_ref: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid pointers for the duration of the calls; the handler is a
    // plain function that never unwinds; the refs are kept for the process's life.
    unsafe {
        let target = GetApplicationEventTarget();
        let handler_status = InstallEventHandler(
            target,
            handler,
            1,
            &spec,
            std::ptr::null_mut(),
            &mut handler_ref,
        );
        let hotkey_status = RegisterEventHotKey(
            KEY_PERIOD,
            STOP_MODIFIERS,
            EventHotKeyId {
                signature: SIGNATURE,
                id: 1,
            },
            target,
            0,
            &mut hotkey_ref,
        );
        Registered {
            handler_status,
            hotkey_status,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_carbon() {
        assert_eq!(EVENT_CLASS_KEYBOARD, 0x6B65_7962);
        assert_eq!(STOP_MODIFIERS, 0x1900);
        assert_eq!(KEY_PERIOD, 47);
        assert!(
            Registered {
                handler_status: 0,
                hotkey_status: 0
            }
            .ok()
        );
        assert!(
            !Registered {
                handler_status: 0,
                hotkey_status: -9878
            }
            .ok()
        );
        // The binding links (the symbols resolve at load time of this test binary).
        let f: EventHandlerProc = handler;
        std::hint::black_box(f);
    }
}
