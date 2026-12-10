//! A secret only this app can read, for sealing files an agent with shell
//! access could otherwise rewrite (DESIGN 10.1: the confirmed settings
//! baseline). The secret is a generic password item in the login keychain,
//! made by the app on first use; the keychain's access list then trusts the
//! app that made it (its code signature), so another process gets an error
//! instead of the secret. No call ever shows keychain UI
//! (`kSecUseAuthenticationUIFail`): a locked keychain or a refused access is
//! an error, and the caller falls back to the stricter behaviour.
//!
//! The UI keys are the deprecated `kSecUseAuthenticationUI` (the
//! replacement needs an `LAContext` from LocalAuthentication) plus
//! `SecKeychainSetUserInteractionAllowed(false)` around the calls, which the
//! file-based login keychain honours for its access prompts.
//!
//! This raises the bar, not a hard boundary: a process running as the user
//! can sign itself with the user's key without a prompt (DESIGN 3.5).

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
#[allow(deprecated)]
use objc2_security::{
    SecItemAdd, SecItemCopyMatching, SecKeychain, SecRandomCopyBytes, kSecAttrAccount,
    kSecAttrLabel, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecMatchLimit,
    kSecMatchLimitOne, kSecRandomDefault, kSecReturnData, kSecUseAuthenticationUI,
    kSecUseAuthenticationUIFail, kSecValueData,
};

/// `errSecItemNotFound`.
const NOT_FOUND: i32 = -25300;

/// Length of a new secret, in bytes.
const SECRET_LEN: usize = 32;

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    /// CommonCrypto, part of libSystem.
    fn CCHmac(
        algorithm: u32,
        key: *const c_void,
        key_length: usize,
        data: *const c_void,
        data_length: usize,
        mac_out: *mut c_void,
    );
}

/// `kCCHmacAlgSHA256`.
const HMAC_SHA256: u32 = 2;

/// HMAC-SHA256 of `data` under `key`.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    // SAFETY: valid pointers and lengths; `out` holds the 32-byte digest.
    unsafe {
        CCHmac(
            HMAC_SHA256,
            key.as_ptr().cast(),
            key.len(),
            data.as_ptr().cast(),
            data.len(),
            out.as_mut_ptr().cast(),
        )
    };
    out
}

/// The secret stored under `service` and `account`, made and stored first
/// when there is none. `Err` carries the OSStatus (a locked keychain, a
/// refused access, no keychain at all).
pub fn keychain_secret(service: &str, account: &str) -> Result<Vec<u8>, i32> {
    keychain_secret_made(service, account).map(|(k, _)| k)
}

/// [`keychain_secret`], and whether this call made the secret (true) or
/// found it already stored (false).
pub fn keychain_secret_made(service: &str, account: &str) -> Result<(Vec<u8>, bool), i32> {
    let mut was: u8 = 1;
    // SAFETY: a valid out pointer; then a plain setter.
    #[allow(deprecated)]
    let saved = unsafe {
        SecKeychain::user_interaction_allowed(NonNull::from(&mut was)) == 0
            && SecKeychain::set_user_interaction_allowed(false) == 0
    };
    let r = secret_no_ui(service, account);
    if saved {
        // SAFETY: a plain setter, back to what it was.
        #[allow(deprecated)]
        unsafe {
            SecKeychain::set_user_interaction_allowed(was != 0)
        };
    }
    r
}

#[allow(deprecated)]
fn secret_no_ui(service: &str, account: &str) -> Result<(Vec<u8>, bool), i32> {
    let service = CFString::from_str(service);
    let account = CFString::from_str(account);
    // SAFETY: immutable static CFStrings from Security.framework.
    let (k_class, k_generic, k_service, k_account, k_ui, k_ui_fail) = unsafe {
        (
            kSecClass,
            kSecClassGenericPassword,
            kSecAttrService,
            kSecAttrAccount,
            kSecUseAuthenticationUI,
            kSecUseAuthenticationUIFail,
        )
    };
    // SAFETY: as above.
    let (k_return, k_limit, k_one) = unsafe { (kSecReturnData, kSecMatchLimit, kSecMatchLimitOne) };
    let t = CFBoolean::new(true);
    let query = CFDictionary::<CFString, CFType>::from_slices(
        &[k_class, k_service, k_account, k_return, k_limit, k_ui],
        &[
            k_generic.as_ref(),
            service.as_ref(),
            account.as_ref(),
            t.as_ref(),
            k_one.as_ref(),
            k_ui_fail.as_ref(),
        ],
    );
    let mut out: *const CFType = std::ptr::null();
    // SAFETY: a valid query and out pointer; success gives a +1 CFData.
    let st = unsafe { SecItemCopyMatching(query.as_opaque(), &mut out) };
    if st == 0 {
        let Some(p) = NonNull::new(out as *mut CFType) else {
            return Err(st);
        };
        // SAFETY: +1 from SecItemCopyMatching.
        let v: CFRetained<CFType> = unsafe { CFRetained::from_raw(p) };
        return match v.downcast_ref::<CFData>() {
            Some(d) if d.to_vec().len() == SECRET_LEN => Ok((d.to_vec(), false)),
            _ => Err(-1),
        };
    }
    if st != NOT_FOUND {
        return Err(st);
    }
    let mut secret = vec![0u8; SECRET_LEN];
    // SAFETY: the default generator and a buffer of `SECRET_LEN` bytes.
    let r = unsafe {
        SecRandomCopyBytes(
            kSecRandomDefault,
            SECRET_LEN,
            NonNull::new(secret.as_mut_ptr().cast()).expect("non-null"),
        )
    };
    if r != 0 {
        return Err(r);
    }
    let data = CFData::from_bytes(&secret);
    let label = CFString::from_str("Familiar for Mac settings seal");
    // SAFETY: immutable static CFStrings from Security.framework.
    let (k_value, k_label) = unsafe { (kSecValueData, kSecAttrLabel) };
    let add = CFDictionary::<CFString, CFType>::from_slices(
        &[k_class, k_service, k_account, k_value, k_label, k_ui],
        &[
            k_generic.as_ref(),
            service.as_ref(),
            account.as_ref(),
            data.as_ref(),
            label.as_ref(),
            k_ui_fail.as_ref(),
        ],
    );
    // SAFETY: valid attributes; no result asked for.
    let st = unsafe { SecItemAdd(add.as_opaque(), std::ptr::null_mut()) };
    if st == 0 { Ok((secret, true)) } else { Err(st) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc_4231_case_2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
