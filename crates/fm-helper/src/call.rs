//! `familiar-mac call <tool> [json]`: one tool call in a one-shot CLI
//! session. Starts the app when nothing answers, like an agent's call.
//! Prints the result's text; exits 1 when the result is an error.

use serde_json::Value;

use crate::cli::{self, CliSession};

pub fn run(args: &[String]) -> i32 {
    let (name, json) = match args {
        [name] => (name.as_str(), "{}"),
        [name, json] => (name.as_str(), json.as_str()),
        _ => {
            eprintln!("usage: familiar-mac call <tool> [json arguments]");
            return 2;
        }
    };
    let arguments: Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "{}",
                cli::usage_error(&format!("the arguments are not JSON: {e}.")).render()
            );
            return 2;
        }
    };
    let mut s = match CliSession::open(true) {
        Ok(s) => s,
        Err(b) => {
            let (target, e) = *b;
            eprintln!("{}", cli::link_error_text(&target, &e, true));
            return 1;
        }
    };
    let (text, is_error) = cli::call_tool(&mut s, name, arguments);
    println!("{text}");
    i32::from(is_error)
}
