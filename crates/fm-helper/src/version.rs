//! `familiar-mac version` (`familiar-desktop version` on Linux).

/// Set by scripts/check-dr.sh so two builds differ in code, not in their DR.
const BUILD_SALT: Option<&str> = option_env!("FM_BUILD_SALT");

pub fn run(_args: &[String]) -> i32 {
    let commit = fm_proto::GIT_COMMIT.unwrap_or("unknown");
    match BUILD_SALT {
        Some(salt) => println!(
            "{} {} (commit {commit}, build {salt})",
            fm_proto::os::HELPER,
            fm_proto::VERSION
        ),
        None => println!(
            "{} {} (commit {commit})",
            fm_proto::os::HELPER,
            fm_proto::VERSION
        ),
    }
    0
}
