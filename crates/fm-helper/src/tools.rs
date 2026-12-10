//! `familiar-mac tools --json`: the tool list this build ships, unfiltered,
//! straight from the fm-proto table (bundle.sh writes it to Resources/tools.json).

pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("--json") => {
            let v = fm_proto::tools::all_tools_json();
            println!(
                "{}",
                serde_json::to_string_pretty(&v).expect("tool list serializes")
            );
            0
        }
        None => {
            for t in fm_proto::tools::TOOLS {
                println!("{:<14} {}", t.name, t.description);
            }
            0
        }
        Some(other) => {
            eprintln!("familiar-mac tools: unknown argument {other:?} (use --json)");
            2
        }
    }
}
