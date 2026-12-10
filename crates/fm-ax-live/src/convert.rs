//! Conversions between Core Foundation values as AX returns them and
//! [`AxValue`] (DESIGN 19.5): strings, numbers, booleans, URLs, elements,
//! arrays, and the AXValue structs (point, size, rect, range) through
//! `AXValueCreate` and `AXValueGetValue`.

use std::ffi::c_void;
use std::ptr::NonNull;

use fm_ax_api::{AxErr, AxValue, Rect};
use objc2_application_services::{AXError, AXUIElement, AXValue as CfAxValue, AXValueType};
use objc2_core_foundation::{
    CFArray, CFAttributedString, CFBoolean, CFCopyTypeIDDescription, CFGetTypeID, CFNull, CFNumber,
    CFRange, CFRetained, CFString, CFType, CFURL, CGPoint, CGRect, CGSize, ConcreteType, Type,
};

use crate::el::LiveEl;

/// The value a live read produced, as an [`AxValue`]. `None` for `CFNull` and
/// for an `AXValue` that wraps an AX error (how
/// `AXUIElementCopyMultipleAttributeValues` reports a missing attribute).
pub fn from_cf(v: &CFType) -> Option<AxValue<LiveEl>> {
    let tid = CFGetTypeID(Some(v));
    if tid == CFString::type_id() {
        let s = v.downcast_ref::<CFString>()?;
        return Some(AxValue::Str(s.to_string()));
    }
    if tid == CFBoolean::type_id() {
        let b = v.downcast_ref::<CFBoolean>()?;
        return Some(AxValue::Bool(b.as_bool()));
    }
    if tid == CFNumber::type_id() {
        let n = v.downcast_ref::<CFNumber>()?;
        if n.is_float_type() {
            return Some(AxValue::Float(n.as_f64().unwrap_or(f64::NAN)));
        }
        return Some(match n.as_i64() {
            Some(i) => AxValue::Int(i),
            None => AxValue::Float(n.as_f64().unwrap_or(f64::NAN)),
        });
    }
    if tid == AXUIElement::type_id() {
        let e = v.downcast_ref::<AXUIElement>()?;
        return Some(AxValue::El(LiveEl(e.retain())));
    }
    if tid == CfAxValue::type_id() {
        let a = v.downcast_ref::<CfAxValue>()?;
        return ax_struct(a);
    }
    if tid == CFArray::type_id() {
        let arr = v.downcast_ref::<CFArray>()?;
        // SAFETY: an AX array holds CF objects; CFType is their common type.
        let arr: &CFArray<CFType> = unsafe { &*(arr as *const CFArray).cast() };
        let items = arr
            .iter()
            .map(|x| from_cf(&x).unwrap_or_else(|| AxValue::Other("null".into())))
            .collect();
        return Some(AxValue::List(items));
    }
    if tid == CFURL::type_id() {
        let u = v.downcast_ref::<CFURL>()?;
        let abs = u.absolute_url();
        let s = match abs {
            Some(a) => a.string().to_string(),
            None => u.string().to_string(),
        };
        return Some(AxValue::Url(s));
    }
    if tid == CFAttributedString::type_id() {
        let a = v.downcast_ref::<CFAttributedString>()?;
        return a.string().map(|s| AxValue::Str(s.to_string()));
    }
    if tid == CFNull::type_id() {
        return None;
    }
    Some(AxValue::Other(describe(v)))
}

/// A short description of a value we do not convert (its CF type name).
fn describe(v: &CFType) -> String {
    let tid = CFGetTypeID(Some(v));
    CFCopyTypeIDDescription(tid)
        .map(|s| s.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn ax_struct(a: &CfAxValue) -> Option<AxValue<LiveEl>> {
    // SAFETY: AXValueGetType only reads the value's type tag.
    let ty = unsafe { a.r#type() };
    match ty {
        AXValueType::CGPoint => {
            let mut p = CGPoint::default();
            get(a, ty, &mut p).then(|| AxValue::Point(p.x, p.y))
        }
        AXValueType::CGSize => {
            let mut s = CGSize::default();
            get(a, ty, &mut s).then(|| AxValue::Size(s.width, s.height))
        }
        AXValueType::CGRect => {
            let mut r = CGRect::default();
            get(a, ty, &mut r).then(|| {
                AxValue::Rect(Rect::new(
                    r.origin.x,
                    r.origin.y,
                    r.size.width,
                    r.size.height,
                ))
            })
        }
        AXValueType::CFRange => {
            let mut r = CFRange {
                location: 0,
                length: 0,
            };
            get(a, ty, &mut r).then(|| AxValue::Range(r.location as i64, r.length as i64))
        }
        // An attribute that failed inside a multi-attribute read.
        AXValueType::AXError => None,
        _ => Some(AxValue::Other("AXValue".into())),
    }
}

/// The AX error an `AXValue` of type AXError carries, if it is one.
pub fn wrapped_error(v: &CFType) -> Option<AxErr> {
    let a = v.downcast_ref::<CfAxValue>()?;
    // SAFETY: reads the type tag only.
    if unsafe { a.r#type() } != AXValueType::AXError {
        return None;
    }
    let mut e = AXError(0);
    get(a, AXValueType::AXError, &mut e).then(|| crate::ax::map_err(e))
}

fn get<T>(a: &CfAxValue, ty: AXValueType, out: &mut T) -> bool {
    let ptr = NonNull::from(out).cast::<c_void>();
    // SAFETY: `out` is a valid, writable `T` whose layout is the C struct that
    // `ty` names (CGPoint, CGSize, CGRect, CFRange or AXError), which is the
    // pairing AXValueGetValue expects.
    unsafe { a.value(ty, ptr) }
}

fn make<T>(ty: AXValueType, v: &mut T) -> Option<CFRetained<CFType>> {
    let ptr = NonNull::from(v).cast::<c_void>();
    // SAFETY: as in `get`: `v` is the C struct for `ty`; AXValueCreate copies it.
    let a = unsafe { CfAxValue::new(ty, ptr) }?;
    Some(a.into())
}

/// The CF value to write or pass as a parameter. `None` for `Other`, which
/// cannot be written back.
pub fn to_cf(v: &AxValue<LiveEl>) -> Option<CFRetained<CFType>> {
    Some(match v {
        AxValue::Bool(b) => {
            let b: &CFType = CFBoolean::new(*b);
            b.retain()
        }
        AxValue::Int(i) => CFNumber::new_i64(*i).into(),
        AxValue::Float(f) => CFNumber::new_f64(*f).into(),
        AxValue::Str(s) => CFString::from_str(s).into(),
        AxValue::Url(s) => CFURL::from_string(None, &CFString::from_str(s), None)?.into(),
        AxValue::Point(x, y) => make(AXValueType::CGPoint, &mut CGPoint::new(*x, *y))?,
        AxValue::Size(w, h) => make(AXValueType::CGSize, &mut CGSize::new(*w, *h))?,
        AxValue::Rect(r) => make(
            AXValueType::CGRect,
            &mut CGRect::new(CGPoint::new(r.x, r.y), CGSize::new(r.w, r.h)),
        )?,
        AxValue::Range(loc, len) => make(
            AXValueType::CFRange,
            &mut CFRange {
                location: *loc as isize,
                length: *len as isize,
            },
        )?,
        AxValue::El(e) => {
            let t: &CFType = e.ax();
            t.retain()
        }
        AxValue::List(items) => {
            let cf: Vec<CFRetained<CFType>> = items.iter().map(to_cf).collect::<Option<_>>()?;
            let arr = CFArray::from_retained_objects(&cf);
            // SAFETY: every array is a CFType.
            unsafe { CFRetained::cast_unchecked::<CFType>(arr) }
        }
        AxValue::Other(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_ax_api::Pid;

    // Pure value conversions: no AX message is sent (DESIGN 19.8).

    fn round(v: AxValue<LiveEl>) -> Option<AxValue<LiveEl>> {
        let cf = to_cf(&v).expect("convertible");
        from_cf(&cf)
    }

    #[test]
    fn ax_structs_round_trip() {
        for v in [
            AxValue::Point(612.5, -140.0),
            AxValue::Size(900.0, 700.25),
            AxValue::Rect(Rect::new(-1440.0, 25.0, 1440.0, 875.0)),
            AxValue::Range(3, 17),
            AxValue::Range(0, 0),
        ] {
            assert_eq!(round(v.clone()), Some(v));
        }
    }

    #[test]
    fn scalars_strings_and_urls_round_trip() {
        for v in [
            AxValue::Bool(true),
            AxValue::Bool(false),
            AxValue::Int(-25205),
            AxValue::Int(i64::MAX),
            AxValue::Float(0.5),
            AxValue::Str("Save As\u{2026} caf\u{e9} \u{1F600}".into()),
            AxValue::Str(String::new()),
            AxValue::Url("https://example.com/a/b?c=1".into()),
            AxValue::Url("file:///Users/x/Letter.rtf".into()),
        ] {
            assert_eq!(round(v.clone()), Some(v));
        }
    }

    #[test]
    fn lists_and_elements_round_trip() {
        let me = LiveEl::application(std::process::id() as Pid);
        let v = AxValue::List(vec![
            AxValue::El(me.clone()),
            AxValue::Str("x".into()),
            AxValue::List(vec![AxValue::Range(1, 2)]),
        ]);
        assert_eq!(round(v.clone()), Some(v));
        assert_eq!(round(AxValue::El(me.clone())), Some(AxValue::El(me)));
        assert_eq!(round(AxValue::List(vec![])), Some(AxValue::List(vec![])));
    }

    #[test]
    fn other_cannot_be_written_and_unknown_types_are_described() {
        assert!(to_cf(&AxValue::Other("x".into())).is_none());
        assert!(to_cf(&AxValue::List(vec![AxValue::Other("x".into())])).is_none());
        let data = objc2_core_foundation::CFData::from_bytes(&[1, 2, 3]);
        let t: &CFType = &data;
        match from_cf(t) {
            Some(AxValue::Other(s)) => assert!(s.contains("Data"), "{s}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn null_and_wrapped_errors_read_as_missing() {
        // SAFETY: reading a static CF constant.
        let null: &CFType = unsafe { objc2_core_foundation::kCFNull }.expect("kCFNull");
        assert_eq!(from_cf(null), None);
        let mut e = AXError::NoValue;
        let wrapped = make(AXValueType::AXError, &mut e).unwrap();
        assert_eq!(from_cf(&wrapped), None);
        assert_eq!(wrapped_error(&wrapped), Some(AxErr::NoValue));
        let s: CFRetained<CFType> = CFString::from_str("x").into();
        assert_eq!(wrapped_error(&s), None);
    }
}
