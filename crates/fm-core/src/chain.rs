//! Who is behind a helper (DESIGN 4.3 item 3): the peer's parent chain up to
//! the first app bundle, each step's path and signing identifier, the agent's
//! working directory, and a display name such as
//! "Claude Code in ~/git/foo, via Herdr".

#[cfg(target_os = "macos")]
use std::ffi::CStr;
use std::path::Path;

use fm_proto::audit::ChainStep;

/// The longest chain walked (a guard against loops).
const MAX_STEPS: usize = 24;

// Linux reads the same four facts from `/proc` (package 3).
#[cfg(target_os = "linux")]
pub use crate::proc_linux::{proc_args, proc_cwd, proc_info, proc_path};

/// One process as `proc_pidinfo` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: i32,
    pub ppid: i32,
    /// The short process name.
    pub name: String,
    /// Start time in microseconds since the epoch (guards against pid reuse).
    pub start_us: u64,
}

#[cfg(target_os = "macos")]
/// `proc_pidinfo(PROC_PIDTBSDINFO)` for `pid`.
pub fn proc_info(pid: i32) -> Option<ProcInfo> {
    // SAFETY: proc_bsdinfo is plain data; all zeroes is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is valid for `size` bytes.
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
    let name = c_chars(&info.pbi_name);
    let name = if name.is_empty() {
        c_chars(&info.pbi_comm)
    } else {
        name
    };
    Some(ProcInfo {
        pid,
        ppid: info.pbi_ppid as i32,
        name,
        start_us: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
    })
}

#[cfg(target_os = "macos")]
fn c_chars(chars: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(target_os = "macos")]
/// The executable path of `pid` (`proc_pidpath`).
pub fn proc_path(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for its length.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

#[cfg(target_os = "macos")]
/// The current working directory of `pid` (`proc_pidinfo(PROC_PIDVNODEPATHINFO)`).
pub fn proc_cwd(pid: i32) -> Option<String> {
    // SAFETY: proc_vnodepathinfo is plain data; all zeroes is valid.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: the buffer is valid for `size` bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&mut info as *mut libc::proc_vnodepathinfo).cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    // vip_path is MAXPATHLEN bytes, declared as 32 x 32 chars by libc.
    let flat: Vec<libc::c_char> = info.pvi_cdir.vip_path.iter().flatten().copied().collect();
    let s = c_chars(&flat);
    (!s.is_empty()).then_some(s)
}

#[cfg(target_os = "macos")]
/// The arguments of `pid` (`sysctl KERN_PROCARGS2`), when readable.
pub fn proc_args(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: a size query with a null buffer.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: the buffer is valid for `size` bytes.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    buf.truncate(size);
    parse_procargs(&buf)
}

#[cfg(target_os = "macos")]
/// Parses a `KERN_PROCARGS2` buffer: argc, the executable path, padding, then argv.
fn parse_procargs(buf: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    let mut rest = &buf[4..];
    // Skip the executable path and the NUL padding after it.
    let end = rest.iter().position(|b| *b == 0)?;
    rest = &rest[end..];
    let start = rest.iter().position(|b| *b != 0)?;
    rest = &rest[start..];
    let mut out = Vec::new();
    for _ in 0..argc.max(0) {
        let Ok(c) = CStr::from_bytes_until_nul(rest) else {
            break;
        };
        out.push(c.to_string_lossy().into_owned());
        rest = &rest[c.to_bytes().len() + 1..];
    }
    Some(out)
}

/// One step of a walked chain, with what naming needs beyond [`ChainStep`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub pid: i32,
    pub name: String,
    pub path: Option<String>,
    pub identifier: Option<String>,
    pub args: Vec<String>,
}

impl Step {
    pub fn to_chain_step(&self) -> ChainStep {
        ChainStep {
            pid: self.pid,
            path: self.path.clone().unwrap_or_else(|| self.name.clone()),
            identifier: self.identifier.clone(),
        }
    }

    /// The app bundle this step runs from, when its path is inside one.
    pub fn bundle_name(&self) -> Option<String> {
        let path = self.path.as_deref()?;
        let i = path.find(".app/Contents/")?;
        let bundle = &path[..i];
        let name = bundle.rsplit('/').next()?;
        (!name.is_empty()).then(|| name.to_string())
    }
}

/// Walks from `pid` up through its parents to the first app bundle
/// (inclusive), or to launchd.
pub fn walk(pid: i32) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut cur = pid;
    while cur > 1 && steps.len() < MAX_STEPS {
        let Some(info) = proc_info(cur) else { break };
        let path = proc_path(cur);
        let identifier = path
            .as_deref()
            .and_then(|p| fm_sec::static_identifier(Path::new(p)));
        let args = proc_args(cur).unwrap_or_default();
        let step = Step {
            pid: cur,
            name: info.name,
            path,
            identifier,
            args,
        };
        let is_app = step.bundle_name().is_some();
        steps.push(step);
        // Stop at the first app bundle above the starting process (the
        // helper itself sits inside Familiar's bundle).
        if is_app && steps.len() > 1 {
            break;
        }
        if info.ppid == cur {
            break;
        }
        cur = info.ppid;
    }
    steps
}

/// A known agent program's display name for a step, if it is one.
pub fn agent_name(step: &Step) -> Option<&'static str> {
    let ident = step.identifier.as_deref().unwrap_or("");
    let path = step.path.as_deref().unwrap_or("");
    let base = path.rsplit('/').next().unwrap_or("");
    if ident == "com.anthropic.claude-code"
        || ident == "com.anthropic.claudefordesktop"
        || base == "claude"
        || step.name == "claude"
    {
        return Some("Claude Code");
    }
    let script = step.args.get(1).map(String::as_str).unwrap_or("");
    let script_base = script.rsplit('/').next().unwrap_or("");
    if step.name == "pi"
        || base == "pi"
        || script_base == "pi"
        || script.contains("/pi-coding-agent/")
    {
        return Some("pi");
    }
    None
}

/// Replaces the home folder at the start of `path` with `~`.
pub fn tilde(path: &str, home: &Path) -> String {
    let h = home.to_string_lossy();
    let h = h.trim_end_matches('/');
    if !h.is_empty() {
        if path == h {
            return "~".to_string();
        }
        if let Some(rest) = path.strip_prefix(h)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

/// "Claude Code in ~/git/foo, via Herdr". `chain[0]` is the helper; the agent
/// is the first known agent program above it, else the helper's parent.
pub fn display_name(chain: &[Step], cwd: Option<&str>, home: &Path) -> String {
    let above = chain.get(1..).unwrap_or(&[]);
    let (agent, agent_idx) = match above.iter().position(|s| agent_name(s).is_some()) {
        Some(i) => (agent_name(&above[i]).unwrap_or("").to_string(), i),
        None => match above.first() {
            Some(s) => (s.name.clone(), 0),
            None => (
                chain
                    .first()
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "unknown client".to_string()),
                0,
            ),
        },
    };
    let via = above
        .iter()
        .skip(agent_idx)
        .find_map(Step::bundle_name)
        .filter(|b| !b.eq_ignore_ascii_case(&agent));
    let mut s = agent;
    if let Some(c) = cwd {
        s.push_str(" in ");
        s.push_str(&tilde(c, home));
    }
    if let Some(v) = via {
        s.push_str(", via ");
        s.push_str(&v);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn step(pid: i32, name: &str, path: &str, ident: Option<&str>) -> Step {
        Step {
            pid,
            name: name.into(),
            path: Some(path.into()),
            identifier: ident.map(String::from),
            args: vec![],
        }
    }

    #[test]
    fn the_test_process_chain_names_its_shell_or_cargo_and_gives_the_cwd() {
        let me = std::process::id() as i32;
        let chain = walk(me);
        assert!(!chain.is_empty());
        assert_eq!(chain[0].pid, me);
        let names: Vec<&str> = chain.iter().map(|s| s.name.as_str()).collect();
        assert!(
            names
                .iter()
                .any(|n| matches!(*n, "cargo" | "zsh" | "bash" | "sh" | "fish" | "login")),
            "chain {names:?}"
        );
        let cwd = proc_cwd(me).expect("own cwd");
        let want = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(PathBuf::from(&cwd).canonicalize().unwrap(), want);
        // The parent's cwd is readable too (same user).
        assert!(proc_cwd(chain[1].pid).is_some());
        let shown = display_name(&chain, Some(&cwd), Path::new("/nonexistent-home"));
        assert!(shown.contains(" in "), "{shown}");
        // Chain steps convert for the audit.
        assert_eq!(chain[0].to_chain_step().pid, me);
        assert!(proc_info(me).unwrap().start_us > 0);
    }

    #[test]
    fn own_args_are_read() {
        let args = proc_args(std::process::id() as i32).expect("own args");
        assert!(!args.is_empty());
        // The test binary of this crate (fm-core since the Linux scaffold).
        assert!(args[0].contains("fm_core"), "{args:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn procargs_parse() {
        let mut b = 2i32.to_ne_bytes().to_vec();
        b.extend_from_slice(b"/usr/bin/node\0\0\0node\0/x/pi\0PATH=/bin\0");
        assert_eq!(parse_procargs(&b).unwrap(), vec!["node", "/x/pi"]);
    }

    #[test]
    fn names_like_the_design() {
        let home = Path::new("/Users/u");
        let chain = vec![
            step(
                10,
                "familiar-mac",
                "/Users/u/Applications/Familiar for Mac.app/Contents/Helpers/familiar-mac",
                Some("io.heretik.familiar-mac.helper"),
            ),
            step(
                9,
                "claude",
                "/Users/u/.local/bin/claude",
                Some("com.anthropic.claude-code"),
            ),
            step(8, "zsh", "/bin/zsh", Some("com.apple.zsh")),
            step(
                7,
                "Herdr",
                "/Applications/Herdr.app/Contents/MacOS/Herdr",
                Some("com.example.herdr"),
            ),
        ];
        assert_eq!(
            display_name(&chain, Some("/Users/u/git/foo"), home),
            "Claude Code in ~/git/foo, via Herdr"
        );
        // pi is a node script.
        let mut node = step(9, "node", "/opt/homebrew/bin/node", None);
        node.args = vec![
            "node".into(),
            "/opt/homebrew/lib/node_modules/@x/pi-coding-agent/dist/cli.js".into(),
        ];
        let chain2 = vec![chain[0].clone(), node, chain[2].clone()];
        assert_eq!(display_name(&chain2, Some("/Users/u"), home), "pi in ~");
        // An unknown parent is named by its process name.
        let chain3 = vec![
            chain[0].clone(),
            step(9, "python3", "/usr/bin/python3", None),
        ];
        assert_eq!(display_name(&chain3, None, home), "python3");
        assert_eq!(tilde("/Users/u2/x", home), "/Users/u2/x");
        assert_eq!(chain[3].bundle_name().as_deref(), Some("Herdr"));
        assert_eq!(chain[0].bundle_name().as_deref(), Some("Familiar for Mac"));
    }
}
