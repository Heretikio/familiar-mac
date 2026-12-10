//! [`LiveAx`]: the AX backend on objc2-application-services (DESIGN 19.5).
//! Every call here is an AX message to another app and needs this process's
//! own Accessibility grant, so nothing in this file runs in a `cargo test`
//! process (DESIGN 19.8); it runs inside the dev or installed app.

use std::ptr::NonNull;

use fm_ax_api::names::{attr, param};
use fm_ax_api::{AxBackend, AxErr, AxValue, Pid, Rect};
use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXIsProcessTrusted, AXUIElement,
};
use objc2_core_foundation::{CFArray, CFRetained, CFString, CFType};

use crate::cfname::{CfName, NameCache, shared};
use crate::convert::{from_cf, to_cf, wrapped_error};
use crate::el::LiveEl;

/// AXError to [`AxErr`].
pub fn map_err(e: AXError) -> AxErr {
    match e {
        AXError::APIDisabled => AxErr::ApiDisabled,
        AXError::CannotComplete => AxErr::CannotComplete,
        AXError::InvalidUIElement => AxErr::InvalidElement,
        AXError::AttributeUnsupported | AXError::ParameterizedAttributeUnsupported => {
            AxErr::AttributeUnsupported
        }
        AXError::ActionUnsupported => AxErr::ActionUnsupported,
        AXError::NoValue => AxErr::NoValue,
        AXError::IllegalArgument => AxErr::IllegalArgument,
        AXError::NotImplemented => AxErr::NotImplemented,
        other => AxErr::Failure(other.0),
    }
}

fn check(e: AXError) -> Result<(), AxErr> {
    if e == AXError::Success {
        Ok(())
    } else {
        Err(map_err(e))
    }
}

/// Takes ownership of a +1 CF object an AX "Copy" call wrote to `out`.
fn owned<T: objc2_core_foundation::Type>(out: *const T) -> Option<CFRetained<T>> {
    // SAFETY: AX "Copy" functions return a retained object (or NULL) that the
    // caller owns, which is exactly what `from_raw` takes over.
    NonNull::new(out.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// The live AX backend.
#[derive(Debug)]
pub struct LiveAx {
    names: &'static NameCache,
}

impl Default for LiveAx {
    fn default() -> LiveAx {
        LiveAx::new()
    }
}

impl LiveAx {
    pub fn new() -> LiveAx {
        LiveAx { names: shared() }
    }

    fn name(&self, n: &'static str) -> CfName {
        self.names.get(n)
    }

    fn copy(&self, el: &LiveEl, name: &'static str) -> Result<Option<CFRetained<CFType>>, AxErr> {
        let n = self.name(name);
        let mut out: *const CFType = std::ptr::null();
        // SAFETY: `el` and the name are valid CF objects; `out` is a valid
        // pointer for the result.
        let e = unsafe {
            el.ax()
                .copy_attribute_value(n.cf(), NonNull::from(&mut out))
        };
        match e {
            AXError::Success => Ok(owned(out)),
            AXError::NoValue => Ok(None),
            other => Err(map_err(other)),
        }
    }

    fn strings(arr: Option<CFRetained<CFArray>>) -> Vec<String> {
        let Some(arr) = arr else {
            return Vec::new();
        };
        // SAFETY: attribute and action name arrays hold CFStrings.
        let arr = unsafe { CFRetained::cast_unchecked::<CFArray<CFString>>(arr) };
        arr.iter().map(|s| s.to_string()).collect()
    }

    /// `AXFrame` is not implemented by every element; when it is missing it is
    /// made from `AXPosition` and `AXSize`, so the engine always sees a frame.
    fn frame_from_parts(&self, el: &LiveEl) -> Result<Option<AxValue<LiveEl>>, AxErr> {
        let v = self.attrs_raw(el, &[attr::AXPosition, attr::AXSize])?;
        Ok(match (&v[0], &v[1]) {
            (Some(AxValue::Point(x, y)), Some(AxValue::Size(w, h))) => {
                Some(AxValue::Rect(Rect::new(*x, *y, *w, *h)))
            }
            _ => None,
        })
    }

    fn attrs_raw(
        &self,
        el: &LiveEl,
        names: &[&'static str],
    ) -> Result<Vec<Option<AxValue<LiveEl>>>, AxErr> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let cf: Vec<CfName> = names.iter().map(|n| self.name(n)).collect();
        let refs: Vec<&CFString> = cf.iter().map(|n| n.cf()).collect();
        let arr = CFArray::from_objects(&refs);
        let mut out: *const CFArray = std::ptr::null();
        // SAFETY: valid element, a CFArray of CFStrings, and a valid out
        // pointer. Options 0: one failing attribute does not stop the others.
        let e = unsafe {
            el.ax().copy_multiple_attribute_values(
                arr.as_opaque(),
                AXCopyMultipleAttributeOptions::empty(),
                NonNull::from(&mut out),
            )
        };
        check(e)?;
        let Some(values) = owned(out) else {
            return Ok(vec![None; names.len()]);
        };
        // SAFETY: the result holds one CF object per requested attribute
        // (AXValue-wrapped errors for the failed ones).
        let values = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(values) };
        let mut result = Vec::with_capacity(names.len());
        for i in 0..names.len() {
            let v = values.get(i);
            result.push(match v {
                Some(v) => {
                    // An element that went away fails the whole read, as a
                    // single-attribute read would.
                    if wrapped_error(&v) == Some(AxErr::InvalidElement) {
                        return Err(AxErr::InvalidElement);
                    }
                    from_cf(&v)
                }
                None => None,
            });
        }
        Ok(result)
    }
}

impl AxBackend for LiveAx {
    type El = LiveEl;

    /// The silent check only; it never prompts.
    fn trusted(&self) -> bool {
        // SAFETY: no arguments; reads this process's TCC state.
        unsafe { AXIsProcessTrusted() }
    }

    fn app_element(&self, pid: Pid) -> LiveEl {
        LiveEl::application(pid)
    }

    fn pid_of(&self, el: &LiveEl) -> Result<Pid, AxErr> {
        let mut pid: Pid = 0;
        // SAFETY: valid element and out pointer.
        check(unsafe { el.ax().pid(NonNull::from(&mut pid)) })?;
        Ok(pid)
    }

    fn attrs(
        &self,
        el: &LiveEl,
        names: &[&'static str],
    ) -> Result<Vec<Option<AxValue<LiveEl>>>, AxErr> {
        let mut v = self.attrs_raw(el, names)?;
        if let Some(i) = names.iter().position(|n| *n == attr::AXFrame)
            && v[i].is_none()
        {
            v[i] = self.frame_from_parts(el)?;
        }
        Ok(v)
    }

    fn attr(&self, el: &LiveEl, name: &'static str) -> Result<Option<AxValue<LiveEl>>, AxErr> {
        match self.copy(el, name) {
            Ok(Some(v)) => Ok(from_cf(&v)),
            Ok(None) => Ok(None),
            Err(AxErr::AttributeUnsupported) if name == attr::AXFrame => {
                match self.frame_from_parts(el)? {
                    Some(f) => Ok(Some(f)),
                    None => Err(AxErr::AttributeUnsupported),
                }
            }
            Err(e) => Err(e),
        }
    }

    fn attr_names(&self, el: &LiveEl) -> Result<Vec<String>, AxErr> {
        let mut out: *const CFArray = std::ptr::null();
        // SAFETY: valid element and out pointer.
        check(unsafe { el.ax().copy_attribute_names(NonNull::from(&mut out)) })?;
        Ok(Self::strings(owned(out)))
    }

    fn action_names(&self, el: &LiveEl) -> Result<Vec<String>, AxErr> {
        let mut out: *const CFArray = std::ptr::null();
        // SAFETY: valid element and out pointer.
        check(unsafe { el.ax().copy_action_names(NonNull::from(&mut out)) })?;
        Ok(Self::strings(owned(out)))
    }

    fn settable(&self, el: &LiveEl, name: &'static str) -> Result<bool, AxErr> {
        let n = self.name(name);
        let mut b: u8 = 0;
        // SAFETY: valid element, name and out pointer (a C Boolean).
        check(unsafe { el.ax().is_attribute_settable(n.cf(), NonNull::from(&mut b)) })?;
        Ok(b != 0)
    }

    fn set_attr(&self, el: &LiveEl, name: &'static str, v: AxValue<LiveEl>) -> Result<(), AxErr> {
        let n = self.name(name);
        let cf = to_cf(&v).ok_or(AxErr::IllegalArgument)?;
        // SAFETY: valid element, name and value.
        check(unsafe { el.ax().set_attribute_value(n.cf(), &cf) })
    }

    fn perform(&self, el: &LiveEl, action: &'static str) -> Result<(), AxErr> {
        let n = self.name(action);
        // SAFETY: valid element and action name.
        check(unsafe { el.ax().perform_action(n.cf()) })
    }

    fn element_at(&self, app: &LiveEl, x: f64, y: f64) -> Result<Option<LiveEl>, AxErr> {
        let mut out: *const AXUIElement = std::ptr::null();
        // SAFETY: valid application element and out pointer.
        let e = unsafe {
            app.ax()
                .copy_element_at_position(x as f32, y as f32, NonNull::from(&mut out))
        };
        match e {
            AXError::Success => Ok(owned(out).map(LiveEl)),
            AXError::NoValue => Ok(None),
            other => Err(map_err(other)),
        }
    }

    fn param_attr(
        &self,
        el: &LiveEl,
        name: &'static str,
        p: AxValue<LiveEl>,
    ) -> Result<Option<AxValue<LiveEl>>, AxErr> {
        let n = self.name(name);
        let cf = to_cf(&p).ok_or(AxErr::IllegalArgument)?;
        let mut out: *const CFType = std::ptr::null();
        // SAFETY: valid element, name, parameter and out pointer.
        let e = unsafe {
            el.ax()
                .copy_parameterized_attribute_value(n.cf(), &cf, NonNull::from(&mut out))
        };
        match e {
            AXError::Success => Ok(owned(out).and_then(|v| from_cf(&v))),
            AXError::NoValue => Ok(None),
            other => Err(map_err(other)),
        }
    }

    fn set_timeout(&self, seconds: f32) {
        // The system-wide element sets the default for every element this
        // process uses; on any other handle it would cover that handle only.
        // SAFETY: valid element; no message is sent. A failure (for example a
        // negative value) leaves the default timeout in place.
        let _ = unsafe { LiveEl::system_wide().ax().set_messaging_timeout(seconds) };
    }

    /// An AXObserver for `pid` on the observer thread (crate::observe).
    fn subscribe(
        &self,
        pid: Pid,
        notifications: &[&'static str],
    ) -> Result<fm_ax_api::observe::Subscription<LiveEl>, AxErr> {
        crate::observe::subscribe(pid, notifications)
    }
}

/// Reads the text of `range` (location, length) from a text element through
/// `AXStringForRange`, the parameterized attribute `mac_get_text` uses for web
/// areas and long text.
pub fn string_for_range(
    ax: &LiveAx,
    el: &LiveEl,
    location: i64,
    length: i64,
) -> Result<Option<String>, AxErr> {
    Ok(ax
        .param_attr(
            el,
            param::AXStringForRange,
            AxValue::Range(location, length),
        )?
        .and_then(|v| v.as_str().map(String::from)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the error mapping is tested here: every other function sends AX
    // messages, which a cargo test process must not do (DESIGN 19.8). The live
    // suite (fm-livetest) covers them through the dev app.

    #[test]
    fn errors_map_to_ax_err() {
        assert_eq!(map_err(AXError::APIDisabled), AxErr::ApiDisabled);
        assert_eq!(map_err(AXError::CannotComplete), AxErr::CannotComplete);
        assert_eq!(map_err(AXError::InvalidUIElement), AxErr::InvalidElement);
        assert_eq!(
            map_err(AXError::ParameterizedAttributeUnsupported),
            AxErr::AttributeUnsupported
        );
        assert_eq!(
            map_err(AXError::ActionUnsupported),
            AxErr::ActionUnsupported
        );
        assert_eq!(map_err(AXError::NoValue), AxErr::NoValue);
        assert_eq!(map_err(AXError::NotImplemented), AxErr::NotImplemented);
        assert_eq!(map_err(AXError::Failure), AxErr::Failure(-25200));
        assert_eq!(map_err(AXError(-1)), AxErr::Failure(-1));
        assert_eq!(check(AXError::Success), Ok(()));
    }
}
