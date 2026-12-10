//! Command line of `familiar-fixture`.

use std::path::PathBuf;

pub const USAGE: &str = "usage: familiar-fixture [--log <file.jsonl>] [--selftest] [--menu-bar]
                        [--slow-ms <n>] [--windows form,list,dialogs,timing,canvas,web]

  --log        JSONL file every control appends to (default: a file in the
               temp folder, printed on stderr)
  --selftest   drive every control in process, check the log, exit 0 or 1
  --menu-bar   switch to a regular app so the menu bar exists (adds a Dock
               icon; the fixture is an accessory app otherwise)
  --slow-ms    how long the slow button blocks (default 3000, over the 2 s
               AX timeout)
  --windows    which windows to open (default: all)";

/// Every window the fixture can open.
pub const WINDOWS: &[&str] = &["form", "list", "dialogs", "timing", "canvas", "web"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub log: Option<PathBuf>,
    pub selftest: bool,
    pub menu_bar: bool,
    pub slow_ms: u64,
    pub windows: Vec<String>,
}

impl Default for Args {
    fn default() -> Args {
        Args {
            log: None,
            selftest: false,
            menu_bar: false,
            slow_ms: 3000,
            windows: WINDOWS.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl Args {
    pub fn wants(&self, window: &str) -> bool {
        self.windows.iter().any(|w| w == window)
    }
}

/// Parses the arguments after the program name. LaunchServices may add a
/// `-psn_...` argument on old systems; it is ignored.
pub fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--log" => {
                let v = it.next().ok_or("--log needs a file")?;
                a.log = Some(PathBuf::from(v));
            }
            "--selftest" => a.selftest = true,
            "--menu-bar" => a.menu_bar = true,
            "--slow-ms" => {
                let v = it.next().ok_or("--slow-ms needs a number")?;
                a.slow_ms = v
                    .parse()
                    .map_err(|_| format!("--slow-ms: {v:?} is not a number"))?;
            }
            "--windows" => {
                let v = it.next().ok_or("--windows needs a list")?;
                let list: Vec<String> = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if let Some(bad) = list.iter().find(|w| !WINDOWS.contains(&w.as_str())) {
                    return Err(format!("--windows: unknown window {bad:?}"));
                }
                a.windows = list;
            }
            s if s.starts_with("-psn_") => {}
            "-h" | "--help" => return Err(USAGE.to_string()),
            other => return Err(format!("unknown argument {other:?}\n\n{USAGE}")),
        }
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &[&str]) -> Result<Args, String> {
        parse(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_every_option() {
        let a = p(&[
            "--log",
            "/private/tmp/x.jsonl",
            "--selftest",
            "--menu-bar",
            "--slow-ms",
            "2500",
            "--windows",
            "form, timing",
            "-psn_0_1234",
        ])
        .unwrap();
        assert_eq!(a.log, Some(PathBuf::from("/private/tmp/x.jsonl")));
        assert!(a.selftest && a.menu_bar);
        assert_eq!(a.slow_ms, 2500);
        assert_eq!(a.windows, vec!["form", "timing"]);
        assert!(a.wants("form") && !a.wants("list"));
        assert_eq!(p(&[]).unwrap(), Args::default());
        assert!(Args::default().wants("web"));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(p(&["--log"]).is_err());
        assert!(p(&["--slow-ms", "soon"]).is_err());
        assert!(p(&["--windows", "form,nope"]).is_err());
        assert!(p(&["--frobnicate"]).is_err());
        assert!(p(&["--help"]).unwrap_err().starts_with("usage:"));
    }
}
