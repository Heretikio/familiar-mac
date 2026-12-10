//! [`LivePlatform`]: running apps from NSWorkspace, process start times from
//! `proc_pidinfo`, windows from `CGWindowListCopyWindowInfo` (which needs no
//! Screen Recording for ids, owners and bounds; titles are never read), and
//! background launching through `NSWorkspace` (DESIGN 7, 19.2, 19.5).
//!
//! None of this needs a permission, so it is tested in `cargo test`.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use fm_ax_api::{
    ActivationPolicy, CgWindow, OpenSpec, Pid, Platform, Rect, RunningApp, SecureInput,
};
use fm_proto::ids::AppSpec;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGRect,
};
use objc2_core_graphics::{
    CGRectMakeWithDictionaryRepresentation, CGSessionCopyCurrentDictionary,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowBounds, kCGWindowIsOnscreen,
    kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerPID,
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL, NSUserDefaults};

/// The live platform.
#[derive(Debug, Default)]
pub struct LivePlatform;

impl LivePlatform {
    pub fn new() -> LivePlatform {
        LivePlatform
    }
}

/// Process start time in microseconds since 1970, from `proc_pidinfo`
/// (`PROC_PIDTBSDINFO`). Together with the pid it names one process for its
/// whole life, so a reused pid never matches an old ref.
pub fn process_start_time(pid: Pid) -> Option<u64> {
    if pid <= 0 {
        return None;
    }
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` is a valid, writable proc_bsdinfo of `size` bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

fn policy(p: NSApplicationActivationPolicy) -> ActivationPolicy {
    if p == NSApplicationActivationPolicy::Accessory {
        ActivationPolicy::Accessory
    } else if p == NSApplicationActivationPolicy::Prohibited {
        ActivationPolicy::Prohibited
    } else {
        ActivationPolicy::Regular
    }
}

fn running_app(a: &NSRunningApplication, start_time: u64) -> RunningApp {
    let path = a
        .bundleURL()
        .or_else(|| a.executableURL())
        .and_then(|u| u.path())
        .map(|p| p.to_string());
    let name = a
        .localizedName()
        .map(|n| n.to_string())
        .or_else(|| {
            path.as_deref()
                .and_then(|p| Path::new(p).file_stem())
                .map(|s| s.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    RunningApp {
        pid: a.processIdentifier(),
        start_time,
        bundle_id: a.bundleIdentifier().map(|b| b.to_string()),
        name,
        path,
        frontmost: a.isActive(),
        hidden: a.isHidden(),
        policy: policy(a.activationPolicy()),
    }
}

fn number(d: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<i64> {
    let v = d.get(key)?;
    v.downcast_ref::<CFNumber>()?.as_i64()
}

fn boolean(d: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<bool> {
    let v = d.get(key)?;
    if let Some(b) = v.downcast_ref::<CFBoolean>() {
        return Some(b.as_bool());
    }
    v.downcast_ref::<CFNumber>()?.as_i64().map(|i| i != 0)
}

fn bounds(d: &CFDictionary<CFString, CFType>) -> Option<Rect> {
    // SAFETY: reading a static CF constant.
    let key: &CFString = unsafe { kCGWindowBounds };
    let v = d.get(key)?;
    let dict = v.downcast_ref::<CFDictionary>()?;
    let mut r = CGRect::default();
    // SAFETY: `dict` is the bounds dictionary CGWindowList produced and `r` is
    // a valid out pointer.
    let ok = unsafe { CGRectMakeWithDictionaryRepresentation(Some(dict), &mut r) };
    ok.then(|| Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height))
}

/// Windows as `CGWindowListCopyWindowInfo` lists them, front to back. Reads
/// only the number, owner pid, bounds, layer and on-screen keys; never
/// `kCGWindowName` (titles come from AX, DESIGN 7).
pub fn cg_windows(on_screen_only: bool) -> Vec<CgWindow> {
    let mut opt = CGWindowListOption::ExcludeDesktopElements;
    if on_screen_only {
        opt |= CGWindowListOption::OptionOnScreenOnly;
    }
    let Some(list) = CGWindowListCopyWindowInfo(opt, 0) else {
        return Vec::new();
    };
    // SAFETY: CGWindowListCopyWindowInfo returns an array of dictionaries with
    // CFString keys.
    let list =
        unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    // SAFETY: static CF constants.
    let (k_num, k_pid, k_layer, k_on) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowLayer,
            kCGWindowIsOnscreen,
        )
    };
    let mut out = Vec::new();
    for d in list.iter() {
        let (Some(id), Some(pid)) = (number(&d, k_num), number(&d, k_pid)) else {
            continue;
        };
        let order = out.len() as u32;
        out.push(CgWindow {
            id: id as u32,
            pid: pid as Pid,
            bounds: bounds(&d).unwrap_or_default(),
            layer: number(&d, k_layer).unwrap_or(0) as i32,
            on_screen: boolean(&d, k_on).unwrap_or(false),
            order,
        });
    }
    out
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const std::ffi::c_char) -> *mut std::ffi::c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut std::ffi::c_void) -> u32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: *const CFString,
        allocator: *const std::ffi::c_void,
        options: u32,
    ) -> *mut CFType;
    fn IOObjectRelease(object: u32) -> i32;
}

/// Seconds since the last real input, from IOHIDSystem's `HIDIdleTime`
/// (nanoseconds). Unlike `CGEventSourceSecondsSinceLastEventType`, it is
/// not reset by the events this process posts to a pid: on macOS 27.2
/// those reset the poster's own CGEventSource reading (and date it up to
/// 0.4 s early), which took Familiar's background try for the user.
fn hid_idle() -> Option<Duration> {
    // SAFETY: IOServiceMatching takes a C string and returns a +1
    // dictionary that IOServiceGetMatchingService consumes; the service is
    // released below; the property is a +1 CF object we take ownership of.
    unsafe {
        let matching = IOServiceMatching(c"IOHIDSystem".as_ptr());
        if matching.is_null() {
            return None;
        }
        let service = IOServiceGetMatchingService(0, matching);
        if service == 0 {
            return None;
        }
        let key = CFString::from_static_str("HIDIdleTime");
        let raw = IORegistryEntryCreateCFProperty(service, &*key, std::ptr::null(), 0);
        IOObjectRelease(service);
        let v = CFRetained::from_raw(std::ptr::NonNull::new(raw)?);
        let ns = v.downcast_ref::<CFNumber>()?.as_i64()?;
        (ns >= 0).then(|| Duration::from_nanos(ns as u64))
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// HIToolbox: true while any process holds secure event input.
    fn IsSecureEventInputEnabled() -> u8;
}

/// Secure event input and its holder. On/off comes from
/// `IsSecureEventInputEnabled`; the holder from the session dictionary's
/// `kCGSSessionSecureInputPID` (present while it is on; the lock screen's
/// `loginwindow`, for one). Neither call needs a permission.
pub fn secure_input() -> SecureInput {
    // SAFETY: a plain C call with no arguments.
    if unsafe { IsSecureEventInputEnabled() } == 0 {
        return SecureInput::Off;
    }
    let holder = CGSessionCopyCurrentDictionary().and_then(|d| {
        // SAFETY: the session dictionary has CFString keys.
        let d = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(d) };
        number(&d, &CFString::from_static_str("kCGSSessionSecureInputPID"))
    });
    SecureInput::On(holder.filter(|p| *p > 0).map(|p| p as Pid))
}

/// Where an app named `name` is installed, by looking in the usual folders.
/// Matches `TextEdit`, `TextEdit.app` and any letter case.
pub fn find_app_by_name(name: &str, home: Option<&Path>) -> Option<PathBuf> {
    let want = fm_proto::text::normalize_app_name(name);
    let mut dirs = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/Applications/Utilities"),
        PathBuf::from("/System/Library/CoreServices"),
    ];
    if let Some(h) = home {
        dirs.insert(1, h.join("Applications"));
    }
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "app")
                && let Some(stem) = p.file_stem()
                && fm_proto::text::normalize_app_name(&stem.to_string_lossy()) == want
            {
                return Some(p);
            }
        }
    }
    None
}

fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
            .join(rest),
        None => PathBuf::from(p),
    }
}

impl LivePlatform {
    /// The bundle URL for an open request, or a message saying why not.
    fn app_url(&self, spec: &AppSpec) -> Result<Retained<NSURL>, String> {
        let ws = NSWorkspace::sharedWorkspace();
        match spec {
            AppSpec::BundleId(id) => ws
                .URLForApplicationWithBundleIdentifier(&NSString::from_str(id))
                .ok_or_else(|| format!("no app with bundle id {id} is installed")),
            AppSpec::Path(p) => {
                let path = expand_home(p);
                if !path.exists() {
                    return Err(format!("{} does not exist", path.display()));
                }
                Ok(NSURL::fileURLWithPath(&NSString::from_str(
                    &path.to_string_lossy(),
                )))
            }
            AppSpec::Name(n) => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                let path = find_app_by_name(n, home.as_deref())
                    .ok_or_else(|| format!("no app named {n:?} is installed"))?;
                Ok(NSURL::fileURLWithPath(&NSString::from_str(
                    &path.to_string_lossy(),
                )))
            }
            AppSpec::Pid(pid) => {
                let a = NSRunningApplication::runningApplicationWithProcessIdentifier(*pid)
                    .ok_or_else(|| format!("no running app has pid {pid}"))?;
                a.bundleURL()
                    .ok_or_else(|| format!("pid {pid} is not an app bundle"))
            }
        }
    }
}

impl Platform for LivePlatform {
    fn bundle_id_at(&self, path: &str) -> Option<String> {
        let path = expand_home(path);
        if !path.is_dir() {
            return None;
        }
        // NSBundle reads Contents/Info.plist (XML or binary); nothing runs.
        let b = NSBundle::bundleWithPath(&NSString::from_str(&path.to_string_lossy()))?;
        let id = b.bundleIdentifier()?.to_string();
        (!id.is_empty()).then_some(id)
    }

    fn settings_language(&self) -> Option<String> {
        // System Settings' own domain, then the global one: the languages
        // it shows, in order of preference.
        let d = NSUserDefaults::initWithSuiteName(
            NSUserDefaults::alloc(),
            Some(&NSString::from_str(fm_proto::policy::SYSTEM_SETTINGS_ID)),
        )?;
        let langs = d.stringArrayForKey(&NSString::from_str("AppleLanguages"))?;
        let first = langs.iter().next()?.to_string();
        (!first.is_empty()).then_some(first)
    }

    fn running_apps(&self) -> Vec<RunningApp> {
        let ws = NSWorkspace::sharedWorkspace();
        ws.runningApplications()
            .iter()
            .filter(|a| !a.isTerminated())
            .map(|a| {
                let pid = a.processIdentifier();
                running_app(&a, process_start_time(pid).unwrap_or(0))
            })
            .collect()
    }

    fn frontmost_pid(&self) -> Option<Pid> {
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|a| a.processIdentifier())
    }

    fn process_start(&self, pid: Pid) -> Option<u64> {
        process_start_time(pid)
    }

    /// `post_keys` below posts through `CGEventPostToPid`.
    fn can_post_keys(&self) -> bool {
        true
    }

    fn windows(&self) -> Vec<CgWindow> {
        cg_windows(false)
    }

    /// Launches or reopens the app in the background: `activates` is always
    /// false in M1 (take-over acts as Never), and nothing is added to the
    /// recent items. The completion block runs on a system queue and reports
    /// through a channel; the wait ends after `timeout`.
    fn open_app(&self, spec: &OpenSpec, timeout: Duration) -> Result<Pid, String> {
        if let AppSpec::Pid(pid) = &spec.app
            && spec.file.is_none()
            && spec.url.is_none()
            && NSRunningApplication::runningApplicationWithProcessIdentifier(*pid).is_some()
        {
            return Ok(*pid);
        }
        let app_url = self.app_url(&spec.app)?;
        let cfg = NSWorkspaceOpenConfiguration::configuration();
        cfg.setActivates(false);
        cfg.setAddsToRecentItems(false);
        cfg.setPromptsUserIfNeeded(false);

        let (tx, rx) = mpsc::sync_channel::<Result<Pid, String>>(1);
        let done = RcBlock::new(move |app: *mut NSRunningApplication, err: *mut NSError| {
            // SAFETY: AppKit passes either a valid running application or a
            // valid error (or NULL), alive for the duration of the block.
            let result = match (unsafe { app.as_ref() }, unsafe { err.as_ref() }) {
                (Some(a), _) => Ok(a.processIdentifier()),
                (None, Some(e)) => Err(e.localizedDescription().to_string()),
                (None, None) => Err("the app did not start".to_string()),
            };
            let _ = tx.try_send(result);
        });

        let ws = NSWorkspace::sharedWorkspace();
        let items: Vec<Retained<NSURL>> = match (&spec.file, &spec.url) {
            (Some(f), _) => vec![NSURL::fileURLWithPath(&NSString::from_str(
                &expand_home(f).to_string_lossy(),
            ))],
            (None, Some(u)) => vec![
                NSURL::URLWithString(&NSString::from_str(u))
                    .ok_or_else(|| format!("{u:?} is not a valid URL"))?,
            ],
            (None, None) => Vec::new(),
        };
        if items.is_empty() {
            ws.openApplicationAtURL_configuration_completionHandler(&app_url, &cfg, Some(&done));
        } else {
            let refs: Vec<&NSURL> = items.iter().map(|u| &**u).collect();
            let arr = NSArray::from_slice(&refs);
            ws.openURLs_withApplicationAtURL_configuration_completionHandler(
                &arr,
                &app_url,
                &cfg,
                Some(&done),
            );
        }
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(_) => Err(format!(
                "the app did not report a launch within {} s",
                timeout.as_secs_f32()
            )),
        }
    }

    /// Key events to `pid` alone through `CGEventPostToPid` (DESIGN 8.1).
    fn post_keys(&self, pid: Pid, events: &[fm_ax_api::input::KeyEvent]) -> Result<(), String> {
        crate::cgevent::post_keys(pid, events)
    }

    fn can_post_mouse(&self) -> bool {
        true
    }

    fn can_post_global(&self) -> bool {
        true
    }

    /// One event to the global HID stream (take-over only, DESIGN 8.2).
    fn post_global(&self, ev: &fm_ax_api::global::GlobalEvent) -> Result<(), String> {
        crate::cgglobal::post_global(ev)
    }

    fn cursor_position(&self) -> Option<(f64, f64)> {
        cursor_location()
    }

    fn warp_cursor(&self, x: f64, y: f64) -> Result<(), String> {
        crate::cgglobal::warp(x, y)
    }

    /// Mouse events to `pid` alone through `CGEventPostToPid` (DESIGN 8.1
    /// step 3); the real cursor does not move.
    fn post_mouse(&self, pid: Pid, events: &[fm_ax_api::mouse::MouseEvent]) -> Result<(), String> {
        crate::cgmouse::post_mouse(pid, events)
    }

    fn can_capture(&self) -> bool {
        true
    }

    /// The silent Screen Recording check (`CGPreflightScreenCaptureAccess`).
    fn screen_capture_allowed(&self) -> bool {
        crate::capture::allowed()
    }

    fn displays(&self) -> Vec<fm_ax_api::capture::Display> {
        crate::capture::displays()
    }

    fn capture_window(
        &self,
        window_id: u32,
        opts: &fm_ax_api::capture::CaptureOpts,
    ) -> Result<fm_ax_api::capture::Image, fm_ax_api::capture::CaptureErr> {
        crate::capture::capture_window(window_id, opts)
    }

    fn capture_display(
        &self,
        display_id: u32,
        exclude_pids: &[Pid],
        exclude_window_ids: &[u32],
        opts: &fm_ax_api::capture::CaptureOpts,
    ) -> Result<fm_ax_api::capture::Image, fm_ax_api::capture::CaptureErr> {
        crate::capture::capture_display(display_id, exclude_pids, exclude_window_ids, opts)
    }

    /// PNG and JPEG through AppKit.
    fn encode(
        &self,
        img: &fm_ax_api::capture::Image,
        enc: fm_ax_api::capture::Encoding,
    ) -> Result<Vec<u8>, String> {
        crate::capture::encode(img, enc)
    }

    /// Time since the last real input of any kind: IOHIDSystem's
    /// `HIDIdleTime` (see [`hid_idle`]), else the HID system state
    /// (`CGEventSourceSecondsSinceLastEventType` with
    /// `kCGAnyInputEventType`), which events this process posts to a pid
    /// reset on macOS 27.2. Reading either needs no permission.
    fn since_user_input(&self) -> Option<Duration> {
        if let Some(d) = hid_idle() {
            return Some(d);
        }
        let s = objc2_core_graphics::CGEventSource::seconds_since_last_event_type(
            objc2_core_graphics::CGEventSourceStateID::HIDSystemState,
            // kCGAnyInputEventType is (CGEventType)~0.
            objc2_core_graphics::CGEventType(u32::MAX),
        );
        (s.is_finite() && s >= 0.0).then(|| Duration::from_secs_f64(s))
    }

    /// `NSRunningApplication activateWithOptions` with no options (macOS
    /// 14 ignores the "ignoring other apps" option). Under cooperative
    /// activation the system may decline a request from an app that is not
    /// active itself; the engine then sets AXFrontmost through
    /// accessibility (DESIGN 8.1).
    fn activate(&self, pid: Pid) -> Result<(), String> {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
            return Err(format!("no running app has pid {pid}"));
        };
        if app.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions::empty()) {
            Ok(())
        } else {
            Err("macOS declined the request to bring the app forward".into())
        }
    }

    fn secure_input(&self) -> SecureInput {
        secure_input()
    }

    /// `NSRunningApplication hide`.
    fn hide(&self, pid: Pid) -> Result<(), String> {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
            return Err(format!("no running app has pid {pid}"));
        };
        if app.hide() {
            Ok(())
        } else {
            Err("macOS declined the request to hide the app".into())
        }
    }

    /// `NSRunningApplication terminate`: the app quits as from its own Quit
    /// menu item, so it can still ask to save. Nothing goes through
    /// accessibility (DECISIONS 28).
    fn terminate(&self, pid: Pid) -> Result<(), String> {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
            return Err(format!("no running app has pid {pid}"));
        };
        if app.terminate() {
            Ok(())
        } else {
            Err("macOS declined the request to quit the app".into())
        }
    }

    fn screen_locked(&self) -> Option<bool> {
        screen_locked()
    }
}

/// Whether the screen is locked: the session dictionary's
/// `CGSSessionScreenIsLocked`, present (true) only while it is. Needs no
/// permission. `None` when there is no session dictionary (no GUI session).
pub fn screen_locked() -> Option<bool> {
    let d = CGSessionCopyCurrentDictionary()?;
    // SAFETY: the session dictionary has CFString keys.
    let d = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(d) };
    Some(boolean(&d, &CFString::from_static_str("CGSSessionScreenIsLocked")).unwrap_or(false))
}

/// The current mouse location in global top-left points. Reading it posts
/// nothing and needs no permission (a fresh CGEvent carries the location).
pub fn cursor_location() -> Option<(f64, f64)> {
    let ev = objc2_core_graphics::CGEvent::new(None)?;
    let p = objc2_core_graphics::CGEvent::location(Some(&ev));
    Some((p.x, p.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nothing here needs a permission: NSWorkspace, proc_pidinfo and the
    // window list without titles are open to every process (DESIGN 19.8).

    #[test]
    fn reads_a_bundle_identity_without_launching() {
        let p = LivePlatform::new();
        assert_eq!(
            p.bundle_id_at("/System/Applications/Calculator.app")
                .as_deref(),
            Some("com.apple.calculator")
        );
        assert_eq!(p.bundle_id_at("/nonexistent/Nothing.app"), None);
        assert_eq!(p.bundle_id_at("/tmp"), None);
    }

    #[test]
    fn reads_the_settings_language_and_the_bundles_around_a_helper() {
        let p = LivePlatform::new();
        // Whatever this Mac's language: a tag, never an empty string.
        if let Some(l) = p.settings_language() {
            assert!(!l.is_empty() && !l.contains(' '), "{l:?}");
        }
        let extra = "/System/Applications/Passwords.app/Contents/Library/LoginItems/PasswordsMenuBarExtra.app";
        if Path::new(extra).is_dir() {
            assert_eq!(p.container_bundle_ids(extra), vec!["com.apple.Passwords"]);
        }
    }

    #[test]
    fn lists_finder_with_a_start_time() {
        let apps = LivePlatform::new().running_apps();
        let finder = apps
            .iter()
            .find(|a| a.bundle_id.as_deref() == Some("com.apple.finder"))
            .expect("Finder is running");
        assert!(finder.pid > 0);
        assert!(finder.start_time > 0, "{finder:?}");
        assert_eq!(
            Some(finder.start_time),
            process_start_time(finder.pid),
            "the listed start time is proc_pidinfo's"
        );
        assert!(!finder.name.is_empty());
        assert!(
            finder
                .path
                .as_deref()
                .is_some_and(|p| p.ends_with("Finder.app"))
        );
    }

    #[test]
    fn process_start_is_stable_for_our_own_pid() {
        let me = std::process::id() as Pid;
        let p = LivePlatform::new();
        let a = p.process_start(me).expect("own start time");
        std::thread::sleep(Duration::from_millis(5));
        let b = p.process_start(me).expect("own start time");
        assert_eq!(a, b);
        let now_us = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        assert!(
            a <= now_us && now_us - a < 24 * 3600 * 1_000_000,
            "{a} vs {now_us}"
        );
        assert_eq!(p.process_start(0), None);
        assert_eq!(p.process_start(-5), None);
    }

    #[test]
    fn windows_have_ids_and_pids_and_no_titles() {
        let ws = LivePlatform::new().windows();
        assert!(
            !ws.is_empty(),
            "the window list is never empty with a display"
        );
        for (i, w) in ws.iter().enumerate() {
            assert!(w.id > 0, "{w:?}");
            assert!(w.pid > 0, "{w:?}");
            assert_eq!(w.order as usize, i, "front to back");
        }
        // CgWindow has no title field: titles need Screen Recording and come
        // from AX instead (DESIGN 7). This destructuring breaks if one is added.
        let CgWindow {
            id: _,
            pid: _,
            bounds: _,
            layer: _,
            on_screen: _,
            order: _,
        } = ws[0];
        let on = cg_windows(true);
        assert!(
            on.iter().all(|w| w.on_screen),
            "on-screen list is on screen"
        );
    }

    #[test]
    fn frontmost_is_a_running_app() {
        let p = LivePlatform::new();
        if let Some(pid) = p.frontmost_pid() {
            assert!(p.running_apps().iter().any(|a| a.pid == pid));
        }
    }

    #[test]
    fn finds_apps_by_name() {
        let te = find_app_by_name("textedit.app", None).expect("TextEdit is installed");
        assert!(te.ends_with("TextEdit.app"), "{te:?}");
        assert!(find_app_by_name("No Such App 7f3a", None).is_none());
    }

    #[test]
    fn open_refuses_unknown_apps_without_launching_anything() {
        let p = LivePlatform::new();
        for app in [
            AppSpec::Name("No Such App 7f3a".into()),
            AppSpec::BundleId("io.heretik.no-such-app".into()),
            AppSpec::Path("/private/tmp/no-such-app-7f3a.app".into()),
            AppSpec::Pid(i32::MAX),
        ] {
            let spec = OpenSpec {
                app,
                file: None,
                url: None,
                activate: false,
            };
            let e = p.open_app(&spec, Duration::from_secs(1)).unwrap_err();
            assert!(!e.is_empty());
        }
    }

    #[test]
    fn the_user_idle_time_can_be_read() {
        let d = LivePlatform::new()
            .since_user_input()
            .expect("the HID idle time");
        assert!(d.as_secs_f64() >= 0.0);
    }

    #[test]
    fn secure_input_can_be_read() {
        // Off, or on with a holder (the lock screen holds it while locked).
        match secure_input() {
            SecureInput::Off => {}
            SecureInput::On(p) => assert!(p.is_none_or(|p| p > 0)),
        }
    }

    #[test]
    fn the_screen_lock_state_can_be_read() {
        // Locked or not, a GUI session answers; a session without one
        // (an ssh login) has no dictionary.
        let _ = screen_locked();
    }

    #[test]
    fn the_cursor_can_be_read() {
        let (x, y) = cursor_location().expect("location");
        assert!(x.is_finite() && y.is_finite());
    }
}
