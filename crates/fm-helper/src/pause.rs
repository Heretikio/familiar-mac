//! `familiar-mac pause` and `familiar-desktop pause|resume`: pause all
//! agents (`familiar/pause`, like the stop key) or resume them
//! (`familiar/resume`). Never starts the app.
//!
//! Only the person resumes agents. On the Mac that is Resume agents in the
//! menu, so `resume` there points at the menu. On Linux the daemon has no
//! menu: `familiar-desktop resume` is the person's local admin command, and
//! it runs only with a terminal on standard input (an agent's shell tool
//! has none).
//!
//! Exit codes: 0 when done or the app is not running (a fresh start is not
//! paused); 1 when the helper could not talk to it; 2 for a usage error or
//! a resume that is not the person's.

use std::io::IsTerminal;

use fm_proto::os::{HELPER, Os, PRODUCT};
use serde_json::json;

use crate::cli::CliSession;
use crate::link::LinkError;

/// Why `resume` is not sent from here, or `None` when it may be.
pub fn resume_refusal(os: Os, terminal: bool) -> Option<String> {
    match os {
        Os::Mac => Some(format!(
            "{HELPER} resume: only the person resumes agents on the Mac: choose Resume agents in the {PRODUCT} menu."
        )),
        Os::Linux if !terminal => Some(format!(
            "{HELPER} resume: only the person resumes agents: run it yourself in a terminal."
        )),
        Os::Linux => None,
    }
}

/// `pause` (with `pause` true) or `resume`.
pub fn run(args: &[String], pause: bool) -> i32 {
    let word = if pause { "pause" } else { "resume" };
    if !args.is_empty() {
        eprintln!("usage: {HELPER} {word}");
        return 2;
    }
    if !pause && let Some(why) = resume_refusal(Os::CURRENT, std::io::stdin().is_terminal()) {
        eprintln!("{why}");
        return 2;
    }
    let mut s = match CliSession::open(false) {
        Ok(s) => s,
        Err(b) => {
            let (target, e) = *b;
            if let LinkError::NotRunning { .. } = e {
                println!("{PRODUCT} is not running (it starts with agents not paused).");
                return 0;
            }
            eprintln!("{}", crate::cli::link_error_text(&target, &e, false));
            return 1;
        }
    };
    let method = if pause {
        "familiar/pause"
    } else {
        "familiar/resume"
    };
    match s.request(method, json!({})) {
        Ok(_) if pause => {
            println!("Agents paused: every agent call answers \"paused\" until you resume.");
            0
        }
        Ok(_) => {
            println!("Agents resumed.");
            0
        }
        Err(e) => {
            eprintln!("{}", e.render());
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_person_resumes() {
        let mac = resume_refusal(Os::Mac, true).unwrap();
        assert!(mac.contains("Resume agents in the"), "{mac}");
        let no_tty = resume_refusal(Os::Linux, false).unwrap();
        assert!(no_tty.contains("run it yourself in a terminal"), "{no_tty}");
        assert_eq!(resume_refusal(Os::Linux, true), None);
    }
}
