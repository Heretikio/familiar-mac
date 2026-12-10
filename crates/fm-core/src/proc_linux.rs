//! The parent chain's process facts on Linux, from `/proc` (DESIGN 4.3 item
//! 3, LINUX-VIABILITY 4.6): `/proc/<pid>/stat` for the short name, the
//! parent and the start time, `/proc/<pid>/exe`, `/proc/<pid>/cwd` and
//! `/proc/<pid>/cmdline`. The signatures match the Mac functions in
//! `chain`, which re-exports these on Linux.
//!
//! Every reader has an `_in(root, ..)` form that reads from another folder
//! laid out like `/proc`, so the parsing is tested against a fake tree on
//! every system (fm-linux compiles this file into its tests on the Mac).

use std::path::Path;

use super::chain::ProcInfo;

/// Where the kernel shows processes.
pub const PROC: &str = "/proc";

/// Parent pid, short name and start time of `pid`.
pub fn proc_info(pid: i32) -> Option<ProcInfo> {
    proc_info_in(Path::new(PROC), pid, clock_ticks())
}

/// The executable path of `pid` (without the ` (deleted)` the kernel adds
/// once the file was replaced).
pub fn proc_path(pid: i32) -> Option<String> {
    proc_path_in(Path::new(PROC), pid)
}

/// The current working directory of `pid`.
pub fn proc_cwd(pid: i32) -> Option<String> {
    proc_cwd_in(Path::new(PROC), pid)
}

/// The arguments of `pid`.
pub fn proc_args(pid: i32) -> Option<Vec<String>> {
    proc_args_in(Path::new(PROC), pid)
}

/// Clock ticks per second, the unit of the start time in `stat`.
pub fn clock_ticks() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if n > 0 { n as u64 } else { 100 }
}

/// [`proc_info`] from the tree at `root`, with `ticks` clock ticks per second.
pub fn proc_info_in(root: &Path, pid: i32, ticks: u64) -> Option<ProcInfo> {
    if pid <= 0 {
        return None;
    }
    let stat = std::fs::read_to_string(root.join(pid.to_string()).join("stat")).ok()?;
    let s = parse_stat(&stat)?;
    let boot = std::fs::read_to_string(root.join("stat"))
        .ok()
        .and_then(|t| parse_btime(&t))?;
    let ticks = ticks.max(1);
    let start_us = boot
        .saturating_mul(1_000_000)
        .saturating_add(s.start_ticks.saturating_mul(1_000_000) / ticks);
    Some(ProcInfo {
        pid,
        ppid: s.ppid,
        name: s.name,
        start_us,
    })
}

/// [`proc_path`] from the tree at `root`.
pub fn proc_path_in(root: &Path, pid: i32) -> Option<String> {
    let p = link_in(root, pid, "exe")?;
    Some(p.strip_suffix(" (deleted)").unwrap_or(&p).to_string())
}

/// [`proc_cwd`] from the tree at `root`.
pub fn proc_cwd_in(root: &Path, pid: i32) -> Option<String> {
    link_in(root, pid, "cwd")
}

/// [`proc_args`] from the tree at `root`. Kernel threads and zombies have
/// an empty `cmdline`: `None`.
pub fn proc_args_in(root: &Path, pid: i32) -> Option<Vec<String>> {
    if pid <= 0 {
        return None;
    }
    let raw = std::fs::read(root.join(pid.to_string()).join("cmdline")).ok()?;
    let args = parse_cmdline(&raw);
    (!args.is_empty()).then_some(args)
}

fn link_in(root: &Path, pid: i32, what: &str) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let p = std::fs::read_link(root.join(pid.to_string()).join(what)).ok()?;
    let s = p.to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

/// The fields of `/proc/<pid>/stat` the chain needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    /// `comm`: the short name (at most 15 bytes), parentheses removed.
    pub name: String,
    pub ppid: i32,
    /// Field 22: start time in clock ticks after boot.
    pub start_ticks: u64,
}

/// Parses one `stat` line. The name sits in parentheses and may itself
/// contain spaces and parentheses, so it runs to the last `)`.
pub fn parse_stat(line: &str) -> Option<Stat> {
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    if close < open {
        return None;
    }
    let name = line[open + 1..close].to_string();
    // After the name: field 3 (state), 4 (ppid), ... 22 (starttime).
    let rest: Vec<&str> = line[close + 1..].split_whitespace().collect();
    let ppid = rest.get(1)?.parse().ok()?;
    let start_ticks = rest.get(19)?.parse().ok()?;
    Some(Stat {
        name,
        ppid,
        start_ticks,
    })
}

/// The boot time (seconds since the epoch) from `/proc/stat`'s `btime` line.
pub fn parse_btime(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("btime "))
        .and_then(|v| v.trim().parse().ok())
}

/// `cmdline` is NUL-separated with a trailing NUL. A process that rewrote
/// its title may have one long string with spaces; it is kept whole.
pub fn parse_cmdline(raw: &[u8]) -> Vec<String> {
    let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(|b| *b == 0)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch(name: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let base = std::env::var_os("FM_TEST_SCRATCH")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("fpl");
        let d = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A `/proc` with one process: pid 4242, parent 4100, started 250 ticks
    /// after a boot at 1_765_000_000.
    fn fake_proc(name: &str) -> PathBuf {
        let root = scratch("proc");
        std::fs::write(
            root.join("stat"),
            "cpu  1 2 3 4\nintr 5\nctxt 6\nbtime 1765000000\nprocesses 7\n",
        )
        .unwrap();
        let p = root.join("4242");
        std::fs::create_dir_all(&p).unwrap();
        // Fields 3.. after the name; field 22 (starttime) is 250.
        let after = "S 4100 4242 4100 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 250 1000 10";
        std::fs::write(p.join("stat"), format!("4242 ({name}) {after}\n")).unwrap();
        std::fs::write(
            p.join("cmdline"),
            b"node\0/home/u/.local/bin/claude\0--resume\0",
        )
        .unwrap();
        std::os::unix::fs::symlink("/usr/bin/node (deleted)", p.join("exe")).unwrap();
        std::os::unix::fs::symlink("/home/u/git/foo", p.join("cwd")).unwrap();
        root
    }

    #[test]
    fn reads_the_four_facts_from_a_proc_tree() {
        let root = fake_proc("node");
        let info = proc_info_in(&root, 4242, 100).unwrap();
        assert_eq!(info.pid, 4242);
        assert_eq!(info.ppid, 4100);
        assert_eq!(info.name, "node");
        assert_eq!(info.start_us, 1_765_000_000 * 1_000_000 + 2_500_000);
        assert_eq!(proc_path_in(&root, 4242).as_deref(), Some("/usr/bin/node"));
        assert_eq!(proc_cwd_in(&root, 4242).as_deref(), Some("/home/u/git/foo"));
        assert_eq!(
            proc_args_in(&root, 4242).unwrap(),
            vec!["node", "/home/u/.local/bin/claude", "--resume"]
        );
        // Unknown and impossible pids.
        assert!(proc_info_in(&root, 77, 100).is_none());
        assert!(proc_path_in(&root, 0).is_none());
        assert!(proc_args_in(&root, -1).is_none());
    }

    #[test]
    fn a_name_with_spaces_and_parentheses_runs_to_the_last_one() {
        let root = fake_proc("Web Content (x)");
        let info = proc_info_in(&root, 4242, 100).unwrap();
        assert_eq!(info.name, "Web Content (x)");
        assert_eq!(info.ppid, 4100);
        assert!(parse_stat("4242 node S 1").is_none());
        assert!(parse_stat("4242 (short) S").is_none());
    }

    #[test]
    fn cmdline_and_btime_edge_cases() {
        assert!(parse_cmdline(b"").is_empty());
        assert!(parse_cmdline(b"\0").is_empty());
        assert_eq!(parse_cmdline(b"sshd: u [priv]"), vec!["sshd: u [priv]"]);
        assert_eq!(parse_cmdline(b"a\0\0b\0"), vec!["a", "", "b"]);
        assert_eq!(parse_btime("cpu 1\nbtime 12\n"), Some(12));
        assert_eq!(parse_btime("cpu 1\n"), None);
        assert!(clock_ticks() > 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_this_process_from_the_real_proc() {
        let me = std::process::id() as i32;
        let info = proc_info(me).unwrap();
        assert_eq!(info.pid, me);
        assert!(info.ppid > 0);
        assert!(info.start_us > 0);
        let exe = std::env::current_exe().unwrap();
        assert_eq!(proc_path(me).unwrap(), exe.to_string_lossy());
        assert_eq!(
            proc_cwd(me).unwrap(),
            std::env::current_dir().unwrap().to_string_lossy()
        );
        assert!(!proc_args(me).unwrap().is_empty());
    }
}
