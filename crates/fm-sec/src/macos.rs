//! Who is on the other end of a Unix socket, and who are we (DESIGN 4.3).
//!
//! The strength of [`check_peer`] follows this process's own signature: a
//! signed process (every bundled helper and app) demands a peer signed with
//! the expected identifier and the same leaf certificate common name as
//! itself; an unsigned process (only ever a `cargo test` or `cargo run`
//! binary) checks the uid only and says so. There is no switch that turns the
//! checks off.
//!
//! The strength is decided once per process, from the first lookup (made at
//! startup, while the bundle on disk is the one that runs), so a later failed
//! lookup (the executable deleted or swapped by an update) cannot turn a
//! signed process into a uid-only one. A process that runs from inside an
//! `.app` bundle but cannot read its own signature refuses every peer.

pub mod seal;

use std::fmt;
use std::io;
use std::os::fd::RawFd;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::OnceLock;

use objc2_core_foundation::{CFArray, CFData, CFDictionary, CFRetained, CFString, CFType, CFURL};
use objc2_security::{
    SecCSFlags, SecCertificate, SecCode, SecRequirement, SecStaticCode, kSecCSSigningInformation,
    kSecCodeInfoCertificates, kSecCodeInfoIdentifier, kSecGuestAttributeAudit,
};

/// What the kernel says about the peer of a connected socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerInfo {
    pub uid: u32,
    pub pid: i32,
    /// The peer's audit token (no pid-reuse race).
    pub audit_token: [u32; 8],
}

fn getsockopt_local<T: Copy>(fd: RawFd, opt: libc::c_int, init: T) -> io::Result<T> {
    let mut v = init;
    let mut len = std::mem::size_of::<T>() as libc::socklen_t;
    // SAFETY: `v` is valid for `len` bytes and getsockopt writes at most that many.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            opt,
            (&mut v as *mut T).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<T>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("getsockopt({opt}) returned {len} bytes"),
        ));
    }
    Ok(v)
}

/// The peer's effective uid (`LOCAL_PEERCRED`).
pub fn peer_cred(fd: RawFd) -> io::Result<u32> {
    // SAFETY: xucred is plain data; all zeroes is a valid value.
    let zero: libc::xucred = unsafe { std::mem::zeroed() };
    let cred = getsockopt_local(fd, libc::LOCAL_PEERCRED, zero)?;
    if cred.cr_version != libc::XUCRED_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected xucred version",
        ));
    }
    Ok(cred.cr_uid)
}

/// The peer's pid (`LOCAL_PEERPID`), for display and the parent chain only.
pub fn peer_pid(fd: RawFd) -> io::Result<i32> {
    getsockopt_local(fd, libc::LOCAL_PEERPID, 0 as libc::pid_t)
}

/// The peer's audit token (`LOCAL_PEERTOKEN`).
pub fn peer_audit_token(fd: RawFd) -> io::Result<[u32; 8]> {
    getsockopt_local(fd, libc::LOCAL_PEERTOKEN, [0u32; 8])
}

/// uid, pid and audit token of the peer.
pub fn peer_info(fd: RawFd) -> io::Result<PeerInfo> {
    Ok(PeerInfo {
        uid: peer_cred(fd)?,
        pid: peer_pid(fd)?,
        audit_token: peer_audit_token(fd)?,
    })
}

/// This process's signature: identifier and leaf certificate common name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningInfo {
    pub identifier: String,
    pub leaf_cn: String,
}

/// The requirement a peer must meet (DESIGN 4.3). No CN is hard-coded: the
/// caller passes its own leaf CN. The requirement language has no escapes, so
/// [`check_peer`] refuses an identifier or CN containing a quote or backslash.
pub fn requirement_text(identifier: &str, cn: &str) -> String {
    format!(
        "anchor apple generic and identifier \"{identifier}\" and certificate leaf[subject.CN] = \"{cn}\""
    )
}

fn quotable(s: &str) -> bool {
    !s.is_empty() && !s.contains(['"', '\\', '\n'])
}

fn flags(bits: u32) -> SecCSFlags {
    SecCSFlags(bits)
}

/// Takes ownership of a +1 CF pointer returned through an out parameter.
///
/// # Safety
/// `ptr` must be null or a +1 retained object of type `T`.
unsafe fn owned<T: objc2_core_foundation::Type>(ptr: *const T) -> Option<CFRetained<T>> {
    NonNull::new(ptr as *mut T).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// The signing information dictionary of a static code object.
fn signing_dict(code: &SecStaticCode) -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    let mut info: *const CFDictionary = std::ptr::null();
    // SAFETY: `info` is a valid out pointer; on success it holds a +1 dictionary.
    let st = unsafe {
        SecCode::copy_signing_information(
            code,
            flags(kSecCSSigningInformation),
            NonNull::from(&mut info),
        )
    };
    if st != 0 {
        return None;
    }
    // SAFETY: success returns a retained CFDictionary with CFString keys.
    let dict = unsafe { owned(info) }?;
    Some(unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(dict) })
}

fn identifier_of(dict: &CFDictionary<CFString, CFType>) -> Option<String> {
    // SAFETY: the key is an immutable static CFString from Security.framework.
    let key: &CFString = unsafe { kSecCodeInfoIdentifier };
    let v = dict.get(key)?;
    v.downcast::<CFString>().ok().map(|s| s.to_string())
}

fn leaf_cn_of(dict: &CFDictionary<CFString, CFType>) -> Option<String> {
    // SAFETY: as above.
    let key: &CFString = unsafe { kSecCodeInfoCertificates };
    let certs = dict.get(key)?.downcast::<CFArray>().ok()?;
    // SAFETY: the certificates entry is an array of SecCertificate, leaf first.
    let certs = unsafe { CFRetained::cast_unchecked::<CFArray<SecCertificate>>(certs) };
    let leaf = certs.get(0)?;
    let mut cn: *const CFString = std::ptr::null();
    // SAFETY: `cn` is a valid out pointer; on success it holds a +1 CFString.
    let st = unsafe { leaf.copy_common_name(NonNull::from(&mut cn)) };
    if st != 0 {
        return None;
    }
    // SAFETY: success returns a retained CFString (or null).
    unsafe { owned(cn) }.map(|s| s.to_string())
}

/// This process's identifier and leaf CN, or `None` when it is unsigned or
/// only ad-hoc signed (as every `cargo` build is). Looked up once, on the
/// first call; later calls return the same answer.
pub fn own_signing() -> Option<SigningInfo> {
    match own_strictness() {
        Strictness::Signed(s) => Some(s.clone()),
        Strictness::Unsigned | Strictness::Unreadable => None,
    }
}

/// How strictly this process checks its peers, fixed for its lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Strictness {
    /// Signed: peers must be signed with the expected id and our leaf CN.
    Signed(SigningInfo),
    /// A cargo build outside any bundle: uid only.
    Unsigned,
    /// Inside an `.app` bundle, yet the signature could not be read: every
    /// peer is refused (never a silent downgrade to uid only).
    Unreadable,
}

fn own_strictness() -> &'static Strictness {
    static MODE: OnceLock<Strictness> = OnceLock::new();
    MODE.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        strictness(lookup_own_signing(), exe.as_deref())
    })
}

/// Whether an executable path lies inside an app bundle.
fn in_bundle(exe: &Path) -> bool {
    let s = exe.to_string_lossy();
    s.contains(".app/Contents/MacOS/") || s.contains(".app/Contents/Helpers/")
}

fn strictness(lookup: Option<SigningInfo>, exe: Option<&Path>) -> Strictness {
    match lookup {
        Some(s) => Strictness::Signed(s),
        // An unknown path is treated as a bundle: refuse rather than trust.
        None if exe.is_none_or(in_bundle) => Strictness::Unreadable,
        None => Strictness::Unsigned,
    }
}

fn lookup_own_signing() -> Option<SigningInfo> {
    let mut me: *mut SecCode = std::ptr::null_mut();
    // SAFETY: valid out pointer; success gives a +1 SecCode.
    let st = unsafe { SecCode::copy_self(SecCSFlags::empty(), NonNull::from(&mut me)) };
    if st != 0 {
        return None;
    }
    // SAFETY: as above.
    let me = unsafe { owned(me as *const SecCode) }?;
    let mut stat: *const SecStaticCode = std::ptr::null();
    // SAFETY: valid out pointer; success gives a +1 SecStaticCode.
    let st = unsafe { me.copy_static_code(SecCSFlags::empty(), NonNull::from(&mut stat)) };
    if st != 0 {
        return None;
    }
    // SAFETY: as above.
    let stat = unsafe { owned(stat) }?;
    let dict = signing_dict(&stat)?;
    Some(SigningInfo {
        identifier: identifier_of(&dict)?,
        leaf_cn: leaf_cn_of(&dict)?,
    })
}

/// The signing identifier of the binary or bundle at `path`, when it has one
/// (used to name the steps of a client's parent chain).
pub fn static_identifier(path: &Path) -> Option<String> {
    let url = CFURL::from_file_path(path)?;
    let mut code: *const SecStaticCode = std::ptr::null();
    // SAFETY: valid out pointer; success gives a +1 SecStaticCode.
    let st = unsafe {
        SecStaticCode::create_with_path(&url, SecCSFlags::empty(), NonNull::from(&mut code))
    };
    if st != 0 {
        return None;
    }
    // SAFETY: as above.
    let code = unsafe { owned(code) }?;
    let dict = signing_dict(&code)?;
    identifier_of(&dict)
}

/// Compiles a requirement string; `Err` carries the OSStatus.
fn make_requirement(text: &str) -> Result<CFRetained<SecRequirement>, i32> {
    let s = CFString::from_str(text);
    let mut req: *mut SecRequirement = std::ptr::null_mut();
    // SAFETY: valid out pointer; success gives a +1 SecRequirement.
    let st = unsafe {
        SecRequirement::create_with_string(&s, SecCSFlags::empty(), NonNull::from(&mut req))
    };
    if st != 0 {
        return Err(st);
    }
    // SAFETY: as above.
    unsafe { owned(req as *const SecRequirement) }.ok_or(st)
}

/// The SecCode of the process behind an audit token, checked against `requirement`.
fn check_audit_token(token: &[u32; 8], requirement: &SecRequirement) -> Result<(), i32> {
    // SAFETY: the token is 32 bytes of plain data.
    let bytes = unsafe { std::slice::from_raw_parts(token.as_ptr().cast::<u8>(), 32) };
    let data = CFData::from_bytes(bytes);
    // SAFETY: an immutable static CFString from Security.framework.
    let key: &CFString = unsafe { kSecGuestAttributeAudit };
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&[key], &[data.as_ref()]);
    let mut guest: *mut SecCode = std::ptr::null_mut();
    // SAFETY: valid arguments; success gives a +1 SecCode.
    let st = unsafe {
        SecCode::copy_guest_with_attributes(
            None,
            Some(attrs.as_opaque()),
            SecCSFlags::empty(),
            NonNull::from(&mut guest),
        )
    };
    if st != 0 {
        return Err(st);
    }
    // SAFETY: as above.
    let guest = unsafe { owned(guest as *const SecCode) }.ok_or(st)?;
    // SAFETY: both objects are valid for the call.
    let st = unsafe { guest.check_validity(SecCSFlags::empty(), Some(requirement)) };
    if st == 0 { Ok(()) } else { Err(st) }
}

/// How a peer was admitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCheck {
    /// Signed self: the peer is signed with the expected identifier and our leaf CN.
    Signed { identifier: String, leaf_cn: String },
    /// Unsigned self (a cargo build): the peer was checked by uid only.
    UidOnly,
}

impl PeerCheck {
    /// One line for logs and `status`.
    pub fn describe(&self) -> String {
        match self {
            PeerCheck::Signed { identifier, .. } => {
                format!("peer verified by code signature as {identifier}")
            }
            PeerCheck::UidOnly => {
                "this build is unsigned, so the peer was checked by uid only".to_string()
            }
        }
    }
}

/// Why a peer was refused.
#[derive(Debug)]
pub enum PeerError {
    Io(io::Error),
    /// A different user.
    WrongUser {
        peer: u32,
        own: u32,
    },
    /// The requirement could not be built (a bad identifier or CN).
    BadRequirement {
        status: i32,
    },
    /// This process runs from an app bundle but could not read its own
    /// signature, so it cannot tell a signed peer from any other.
    OwnSignatureUnreadable,
    /// The peer's signature does not meet the requirement (or it is unsigned).
    Signature {
        expected: String,
        status: i32,
    },
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeerError::Io(e) => write!(f, "cannot read the peer's credentials: {e}"),
            PeerError::WrongUser { peer, own } => {
                write!(f, "peer runs as uid {peer}, not {own}")
            }
            PeerError::OwnSignatureUnreadable => write!(
                f,
                "this copy of Familiar for Mac cannot read its own code signature (was the bundle replaced while it ran?), so it admits no peer until it restarts"
            ),
            PeerError::BadRequirement { status } => {
                write!(f, "cannot build the signing requirement (status {status})")
            }
            PeerError::Signature { expected, status } => write!(
                f,
                "peer is not {expected} signed by this Mac's identity (status {status})"
            ),
        }
    }
}

impl std::error::Error for PeerError {}

impl From<io::Error> for PeerError {
    fn from(e: io::Error) -> Self {
        PeerError::Io(e)
    }
}

/// Checks the peer of a connected Unix socket (DESIGN 4.3 rule above).
pub fn check_peer(fd: RawFd, expected_identifier: &str) -> Result<PeerCheck, PeerError> {
    check_peer_info(&peer_info(fd)?, expected_identifier)
}

/// The same check on credentials already read (lets tests forge a peer).
pub fn check_peer_info(info: &PeerInfo, expected_identifier: &str) -> Result<PeerCheck, PeerError> {
    check_peer_as(info, expected_identifier, own_strictness())
}

fn check_peer_as(
    info: &PeerInfo,
    expected_identifier: &str,
    mode: &Strictness,
) -> Result<PeerCheck, PeerError> {
    // SAFETY: getuid cannot fail.
    let own = unsafe { libc::getuid() };
    if info.uid != own {
        return Err(PeerError::WrongUser {
            peer: info.uid,
            own,
        });
    }
    let me = match mode {
        Strictness::Signed(me) => me.clone(),
        Strictness::Unsigned => return Ok(PeerCheck::UidOnly),
        Strictness::Unreadable => return Err(PeerError::OwnSignatureUnreadable),
    };
    if !quotable(expected_identifier) || !quotable(&me.leaf_cn) {
        return Err(PeerError::BadRequirement { status: -1 });
    }
    let text = requirement_text(expected_identifier, &me.leaf_cn);
    let req = make_requirement(&text).map_err(|status| PeerError::BadRequirement { status })?;
    check_audit_token(&info.audit_token, &req).map_err(|status| PeerError::Signature {
        expected: expected_identifier.to_string(),
        status,
    })?;
    Ok(PeerCheck::Signed {
        identifier: expected_identifier.to_string(),
        leaf_cn: me.leaf_cn,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn socketpair_peer_is_this_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        let info = peer_info(a.as_raw_fd()).unwrap();
        assert_eq!(info.uid, unsafe { libc::getuid() });
        assert_eq!(info.pid, std::process::id() as i32);
        assert_ne!(info.audit_token, [0u32; 8], "an audit token is returned");
        assert_eq!(
            info.audit_token[5],
            std::process::id(),
            "token carries the pid"
        );
    }

    #[test]
    fn unsigned_test_binary_checks_uid_only() {
        assert_eq!(
            own_signing(),
            None,
            "cargo test binaries are ad-hoc signed only"
        );
        let (a, _b) = UnixStream::pair().unwrap();
        let r = check_peer(a.as_raw_fd(), "io.heretik.familiar-mac.dev.helper").unwrap();
        assert_eq!(r, PeerCheck::UidOnly);
        assert!(r.describe().contains("uid only"));
    }

    #[test]
    fn a_different_uid_is_refused() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut info = peer_info(a.as_raw_fd()).unwrap();
        info.uid = info.uid.wrapping_add(1);
        match check_peer_info(&info, "io.heretik.familiar-mac.helper") {
            Err(PeerError::WrongUser { .. }) => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn strictness_is_never_weaker_inside_a_bundle() {
        let signed = SigningInfo {
            identifier: "io.heretik.familiar-mac.helper".into(),
            leaf_cn: "Apple Development: Test Person (ABCDE12345)".into(),
        };
        let helper =
            Path::new("/Users/x/Applications/Familiar for Mac.app/Contents/Helpers/familiar-mac");
        let app =
            Path::new("/Users/x/Applications/Familiar for Mac.app/Contents/MacOS/familiar-mac-app");
        let cargo = Path::new("/Users/x/git/familiar-mac/target/debug/familiar-mac");
        assert_eq!(
            strictness(Some(signed.clone()), Some(helper)),
            Strictness::Signed(signed)
        );
        assert_eq!(strictness(None, Some(cargo)), Strictness::Unsigned);
        assert_eq!(strictness(None, Some(helper)), Strictness::Unreadable);
        assert_eq!(strictness(None, Some(app)), Strictness::Unreadable);
        assert_eq!(strictness(None, None), Strictness::Unreadable);
    }

    #[test]
    fn an_unreadable_own_signature_refuses_every_peer() {
        let (a, _b) = UnixStream::pair().unwrap();
        let info = peer_info(a.as_raw_fd()).unwrap();
        match check_peer_as(
            &info,
            "io.heretik.familiar-mac.helper",
            &Strictness::Unreadable,
        ) {
            Err(PeerError::OwnSignatureUnreadable) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(
            check_peer_as(
                &info,
                "io.heretik.familiar-mac.helper",
                &Strictness::Unsigned
            )
            .unwrap(),
            PeerCheck::UidOnly
        );
    }

    #[test]
    fn requirement_text_is_exact_and_compiles() {
        let t = requirement_text(
            "io.heretik.familiar-mac.helper",
            "Apple Development: Test Person (ABCDE12345)",
        );
        assert_eq!(
            t,
            "anchor apple generic and identifier \"io.heretik.familiar-mac.helper\" and certificate leaf[subject.CN] = \"Apple Development: Test Person (ABCDE12345)\""
        );
        assert!(make_requirement(&t).is_ok());
        assert!(quotable("Apple Development: Test Person (ABCDE12345)"));
        assert!(!quotable("a\"b") && !quotable("c\\d") && !quotable(""));
    }

    #[test]
    fn own_process_does_not_meet_a_signed_requirement() {
        let (a, _b) = UnixStream::pair().unwrap();
        let info = peer_info(a.as_raw_fd()).unwrap();
        let req = make_requirement(&requirement_text(
            "io.heretik.familiar-mac.helper",
            "Nobody",
        ))
        .unwrap();
        assert!(check_audit_token(&info.audit_token, &req).is_err());
    }

    #[test]
    fn static_identifiers_of_system_binaries() {
        assert_eq!(
            static_identifier(Path::new("/usr/bin/true")).as_deref(),
            Some("com.apple.true")
        );
        assert_eq!(static_identifier(Path::new("/nonexistent/binary")), None);
    }
}
