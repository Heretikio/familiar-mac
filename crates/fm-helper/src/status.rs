//! `familiar-mac status [--json]`: what the running app reports about itself
//! (`familiar/status`). Never starts the app; exits 1 when it is not running.

use fm_proto::os::PRODUCT;
use serde_json::{Value, json};

use crate::cli::{self, CliSession};

pub fn run(args: &[String]) -> i32 {
    let as_json = match args {
        [] => false,
        [a] if a == "--json" => true,
        _ => {
            eprintln!("usage: familiar-mac status [--json]");
            return 2;
        }
    };
    let mut s = match CliSession::open(false) {
        Ok(s) => s,
        Err(b) => {
            let (target, e) = *b;
            let text = cli::link_error_text(&target, &e, false);
            if as_json {
                print_json(&json!({
                    "running": false,
                    "socket": target.socket.display().to_string(),
                    "error": text,
                }));
            } else {
                println!("{text}");
            }
            return 1;
        }
    };
    match s.request("familiar/status", json!({})) {
        Ok(mut v) => {
            if let Value::Object(o) = &mut v {
                o.entry("running").or_insert(json!(true));
                o.entry("socket")
                    .or_insert(json!(s.target.socket.display().to_string()));
            }
            if as_json {
                print_json(&v);
            } else {
                println!("{PRODUCT} {} is running.", s.ack.app_version);
                if let Value::Object(o) = &v {
                    for (k, val) in o {
                        match val {
                            Value::String(t) => println!("{k}: {t}"),
                            other => println!("{k}: {other}"),
                        }
                    }
                }
            }
            0
        }
        Err(e) => {
            eprintln!("{}", e.render());
            1
        }
    }
}

fn print_json(v: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(v).expect("JSON values serialize")
    );
}
