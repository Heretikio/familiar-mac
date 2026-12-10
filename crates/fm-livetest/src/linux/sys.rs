//! What the run leaves behind: listening sockets and this user's processes,
//! read straight from `/proc` (no `ss`, no `ps`), compared before and after
//! (LINUX-PACKAGES package 5: "process list and listening ports compared
//! before and after").

use std::collections::BTreeSet;
use std::path::Path;

/// One listening TCP socket or bound UDP socket, as `tcp 127.0.0.1:631`.
pub type Listener = String;

/// TCP LISTEN and UDP unconnected-bound sockets in one `/proc/net` table.
/// `proto` is `tcp`, `tcp6`, `udp` or `udp6`.
pub fn parse_proc_net(text: &str, proto: &str) -> Vec<Listener> {
    let want = if proto.starts_with("tcp") { "0A" } else { "07" };
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 || f[3] != want {
            continue;
        }
        if let Some(addr) = decode_addr(f[1]) {
            out.push(format!("{proto} {addr}"));
        }
    }
    out
}

/// `0100007F:0277` as `127.0.0.1:631`; IPv6 as `[a:b:c:d:e:f:g:h]:port`.
fn decode_addr(hex: &str) -> Option<String> {
    let (ip, port) = hex.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    match ip.len() {
        8 => {
            let v = u32::from_str_radix(ip, 16).ok()?;
            let b = v.to_le_bytes();
            Some(format!("{}.{}.{}.{}:{port}", b[0], b[1], b[2], b[3]))
        }
        32 => {
            let mut bytes = Vec::with_capacity(16);
            for w in 0..4 {
                let word = u32::from_str_radix(&ip[w * 8..w * 8 + 8], 16).ok()?;
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            let groups: Vec<String> = bytes
                .chunks(2)
                .map(|c| format!("{:x}", u16::from_be_bytes([c[0], c[1]])))
                .collect();
            Some(format!("[{}]:{port}", groups.join(":")))
        }
        _ => None,
    }
}

/// Every listener on this machine (all four tables).
pub fn listeners() -> BTreeSet<Listener> {
    let mut s = BTreeSet::new();
    for proto in ["tcp", "tcp6", "udp", "udp6"] {
        if let Ok(t) = std::fs::read_to_string(format!("/proc/net/{proto}")) {
            s.extend(parse_proc_net(&t, proto));
        }
    }
    s
}

/// One process of this user.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Proc {
    pub pid: i32,
    /// Start time in clock ticks after boot (field 22 of `stat`): with the
    /// pid it names one process even when pids are reused.
    pub start: u64,
    pub ppid: i32,
    pub comm: String,
    pub cmd: String,
    pub cgroup: String,
}

/// `(comm, ppid, start)` from `/proc/<pid>/stat`. The command name may
/// hold spaces and parentheses, so the fields after it are found from the
/// last `)`.
pub fn parse_stat(s: &str) -> Option<(String, i32, u64)> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let comm = s.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = s.get(close + 1..)?.split_whitespace().collect();
    // rest[0] is field 3 (state); ppid is field 4, starttime field 22.
    let ppid = rest.get(1)?.parse().ok()?;
    let start = rest.get(19)?.parse().ok()?;
    Some((comm, ppid, start))
}

/// The real uid from `/proc/<pid>/status`.
pub fn parse_status_uid(s: &str) -> Option<u32> {
    s.lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|r| r.split_whitespace().next())
        .and_then(|u| u.parse().ok())
}

/// This user's processes.
pub fn processes(uid: u32) -> Vec<Proc> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let base = Path::new("/proc").join(pid.to_string());
        let Some(status) = std::fs::read_to_string(base.join("status")).ok() else {
            continue;
        };
        if parse_status_uid(&status) != Some(uid) {
            continue;
        }
        let Some((comm, ppid, start)) = std::fs::read_to_string(base.join("stat"))
            .ok()
            .as_deref()
            .and_then(parse_stat)
        else {
            continue;
        };
        let cmd = std::fs::read(base.join("cmdline"))
            .map(|b| {
                String::from_utf8_lossy(&b)
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let cgroup = std::fs::read_to_string(base.join("cgroup"))
            .unwrap_or_default()
            .trim()
            .to_string();
        out.push(Proc {
            pid,
            start,
            ppid,
            comm,
            cmd,
            cgroup,
        });
    }
    out.sort();
    out
}

/// Processes in `after` that were not in `before` (same pid and start).
pub fn new_since(before: &[Proc], after: &[Proc]) -> Vec<Proc> {
    let seen: BTreeSet<(i32, u64)> = before.iter().map(|p| (p.pid, p.start)).collect();
    after
        .iter()
        .filter(|p| !seen.contains(&(p.pid, p.start)))
        .cloned()
        .collect()
}

/// Whether a process belongs to the test: the session unit's cgroup, a
/// `fam-app-*` unit, or a Familiar or fixture command line.
pub fn is_test_process(p: &Proc) -> bool {
    const MARKS: &[&str] = &[
        "familiar-test-session.service",
        "/fam-app-",
        "familiar-desktop",
        "fixture.py",
        "familiar-test",
        "fm-atspi-record",
    ];
    MARKS
        .iter()
        .any(|m| p.cgroup.contains(m) || p.cmd.contains(m))
}

/// The leftovers after a run: new processes of the test, leaving out this
/// harness and the processes it is running right now (`own` pids).
pub fn leftovers(before: &[Proc], after: &[Proc], own: &[i32]) -> (Vec<Proc>, Vec<Proc>) {
    let fresh: Vec<Proc> = new_since(before, after)
        .into_iter()
        .filter(|p| !own.contains(&p.pid) && !own.contains(&p.ppid))
        .collect();
    fresh.into_iter().partition(is_test_process)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:0277 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1 1 0 100 0 0 10 0\n   1: 0100007F:A1B2 0100007F:0277 01 00000000:00000000 00:00000000 00000000  1000        0 2 1 0 20 4 30 10 -1\n";
    const TCP6: &str = "  sl  local_address                         remote_address                        st\n   0: 00000000000000000000000001000000:0016 00000000000000000000000000000000:0000 0A 0\n";
    const UDP: &str = "  sl  local_address rem_address   st\n  1: 00000000:14E9 00000000:0000 07 0\n  2: 0100007F:0035 0100007F:9999 01 0\n";

    #[test]
    fn listening_sockets_decode() {
        assert_eq!(parse_proc_net(TCP, "tcp"), vec!["tcp 127.0.0.1:631"]);
        assert_eq!(
            parse_proc_net(TCP6, "tcp6"),
            vec!["tcp6 [0:0:0:0:0:0:0:1]:22"]
        );
        assert_eq!(parse_proc_net(UDP, "udp"), vec!["udp 0.0.0.0:5353"]);
        assert!(parse_proc_net("header only\n", "tcp").is_empty());
    }

    #[test]
    fn stat_parses_with_spaces_and_parens_in_the_name() {
        let s = "4242 (Web Content (x)) S 4200 4242 4242 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 1 2 3";
        assert_eq!(
            parse_stat(s),
            Some(("Web Content (x)".to_string(), 4200, 987654))
        );
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(
            parse_status_uid("Name:\tx\nUid:\t1000\t1000\t1000\t1000\n"),
            Some(1000)
        );
        assert_eq!(parse_status_uid("Name:\tx\n"), None);
    }

    fn p(pid: i32, start: u64, ppid: i32, cmd: &str, cgroup: &str) -> Proc {
        Proc {
            pid,
            start,
            ppid,
            comm: cmd.split(' ').next().unwrap_or("").to_string(),
            cmd: cmd.into(),
            cgroup: cgroup.into(),
        }
    }

    #[test]
    fn leftovers_are_new_test_processes_only() {
        let before = vec![p(10, 1, 1, "bash", "0::/user.slice/session-1.scope")];
        let after = vec![
            p(10, 1, 1, "bash", "0::/user.slice/session-1.scope"),
            // pid reused by a new process: new.
            p(
                11,
                9,
                1,
                "/usr/bin/gnome-shell --headless",
                "0::/user.slice/user@1000.service/app.slice/familiar-test-session.service",
            ),
            p(
                12,
                9,
                1,
                "python3 /h/familiar-desktop/fixture-gtk/fixture.py",
                "0::/user.slice/user@1000.service/app.slice/fam-app-fixture.service",
            ),
            p(13, 9, 1, "sleep 60", "0::/user.slice/session-7.scope"),
            p(14, 9, 99, "ss -ltn", "0::/user.slice/session-1.scope"),
            p(
                99,
                9,
                10,
                "fm-livetest linux",
                "0::/user.slice/session-1.scope",
            ),
        ];
        let (test, other) = leftovers(&before, &after, &[99]);
        assert_eq!(test.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![11, 12]);
        assert_eq!(other.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![13]);
        assert_eq!(new_since(&after, &after), vec![]);
    }
}
