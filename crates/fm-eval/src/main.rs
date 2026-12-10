//! `fm-eval`: see `fm_eval::cli` and docs/EVALS.md.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ExitCode::from(fm_eval::cli::main(&args))
}
