//! The startup responsibility check (DESIGN 3.2).
//!
//! macOS charges a process's privileges to its "responsible" process. An app
//! started by LaunchServices or launchd is responsible for itself; an app
//! spawned from a terminal or an agent host is charged to that host and would
//! quietly use its grants. The app therefore checks at startup that it is its
//! own responsible process, and otherwise relaunches itself as a new instance.
//!
//! The lookup uses `responsibility_get_pid_responsible_for_pid`, found with
//! `dlsym` (read-only, undocumented; DECISIONS 12). When the symbol is missing
//! the fallback is `getppid() == 1`, which is weaker: an orphaned child keeps
//! the responsibility it inherited. The method used is recorded and reported.

use fm_proto::ui::ResponsibilityState;

/// The marker argument a relaunched instance carries, so a relaunch that
/// still fails the check does not relaunch again.
pub const RELAUNCH_MARKER: &str = "--fm-relaunched";

/// How the check was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `responsibility_get_pid_responsible_for_pid` resolved.
    Responsibility,
    /// The symbol is missing; `getppid() == 1` was used.
    Ppid,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Responsibility => "responsibility",
            Method::Ppid => "ppid",
        }
    }
}

/// What the process found out about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub pid: i32,
    /// The responsible pid, when the lookup symbol resolved.
    pub responsible: Option<i32>,
    pub ppid: i32,
}

/// What startup does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Charged to itself: go on (AX, socket, everything).
    Proceed,
    /// Charged to someone else: no AX, no socket; relaunch as a new instance and exit.
    Relaunch,
    /// Already relaunched once and still charged to someone else: stay up,
    /// show it in the menu, and answer every call with `launch_error`.
    LaunchedWrongly,
}

/// The decision table of DESIGN 3.2.
pub fn decide(p: &Probe, marker_present: bool) -> (Decision, ResponsibilityState) {
    let (method, ok) = match p.responsible {
        Some(r) => (Method::Responsibility, r == p.pid),
        None => (Method::Ppid, p.ppid == 1),
    };
    let decision = if ok {
        Decision::Proceed
    } else if marker_present {
        Decision::LaunchedWrongly
    } else {
        Decision::Relaunch
    };
    let state = ResponsibilityState {
        ok,
        method: method.as_str().to_string(),
        pid: p.pid,
        responsible_pid: p.responsible,
    };
    (decision, state)
}

type ResponsibleFn = unsafe extern "C" fn(libc::pid_t) -> libc::pid_t;

/// Looks up the responsible pid of `pid`, or `None` when the symbol is missing.
pub fn responsible_pid(pid: i32) -> Option<i32> {
    let name = c"responsibility_get_pid_responsible_for_pid";
    // SAFETY: dlsym with RTLD_DEFAULT and a NUL-terminated name only reads.
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: the symbol is a system library function with the C
    // signature `pid_t (pid_t)`; it reads kernel state and has no side effects.
    let f: ResponsibleFn = unsafe { std::mem::transmute::<*mut libc::c_void, ResponsibleFn>(sym) };
    // SAFETY: see above.
    let r = unsafe { f(pid) };
    (r > 0).then_some(r)
}

/// Probes the current process.
pub fn probe_self() -> Probe {
    let pid = std::process::id() as i32;
    // SAFETY: getppid cannot fail.
    let ppid = unsafe { libc::getppid() };
    Probe {
        pid,
        responsible: responsible_pid(pid),
        ppid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(responsible: Option<i32>, ppid: i32) -> Probe {
        Probe {
            pid: 500,
            responsible,
            ppid,
        }
    }

    #[test]
    fn decision_table() {
        // (responsible, ppid, marker) -> decision, ok, method
        type Row = (Option<i32>, i32, bool, Decision, bool, &'static str);
        let rows: &[Row] = &[
            // Own pid: proceed, with or without the marker.
            (
                Some(500),
                1,
                false,
                Decision::Proceed,
                true,
                "responsibility",
            ),
            (
                Some(500),
                77,
                false,
                Decision::Proceed,
                true,
                "responsibility",
            ),
            (
                Some(500),
                1,
                true,
                Decision::Proceed,
                true,
                "responsibility",
            ),
            // Another pid: relaunch; with the marker: launched wrongly.
            (
                Some(321),
                1,
                false,
                Decision::Relaunch,
                false,
                "responsibility",
            ),
            (
                Some(321),
                1,
                true,
                Decision::LaunchedWrongly,
                false,
                "responsibility",
            ),
            // Symbol missing: ppid 1 proceeds, another ppid relaunches.
            (None, 1, false, Decision::Proceed, true, "ppid"),
            (None, 1, true, Decision::Proceed, true, "ppid"),
            (None, 4242, false, Decision::Relaunch, false, "ppid"),
            (None, 4242, true, Decision::LaunchedWrongly, false, "ppid"),
        ];
        for (resp, ppid, marker, want, ok, method) in rows {
            let (d, s) = decide(&probe(*resp, *ppid), *marker);
            assert_eq!(d, *want, "{resp:?} {ppid} {marker}");
            assert_eq!(s.ok, *ok);
            assert_eq!(s.method, *method);
            assert_eq!(s.pid, 500);
            assert_eq!(s.responsible_pid, *resp);
        }
    }

    #[test]
    fn the_symbol_resolves_on_this_mac_and_a_test_is_not_its_own_responsible() {
        // From cargo test the responsible process is the terminal host, never
        // the test binary itself (the trap of DESIGN 3.2). Reading it is harmless.
        let p = probe_self();
        assert_eq!(p.pid, std::process::id() as i32);
        if let Some(r) = p.responsible {
            assert_ne!(r, p.pid, "a test process should be charged to its host");
            let (d, _) = decide(&p, false);
            assert_eq!(d, Decision::Relaunch);
        }
    }
}
