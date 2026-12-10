//! The daemon's command line.

use std::path::PathBuf;

pub const USAGE: &str = "usage: familiar-desktop-app [--version] [--fake-backend <snapshot.json>]";

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Options {
    Version,
    Help,
    /// Serve; with the fakes from a snapshot when given (dev builds only).
    Run {
        fake_backend: Option<PathBuf>,
    },
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Options, String> {
        let mut fake_backend = None;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--version" | "-V" | "version" => return Ok(Options::Version),
                "--help" | "-h" | "help" => return Ok(Options::Help),
                "--fake-backend" => {
                    let p = it.next().ok_or("--fake-backend needs a snapshot path")?;
                    fake_backend = Some(PathBuf::from(p));
                }
                other => return Err(format!("unknown argument {other:?}")),
            }
        }
        Ok(Options::Run { fake_backend })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_the_three_forms() {
        assert_eq!(
            Options::parse(&[]).unwrap(),
            Options::Run { fake_backend: None }
        );
        assert_eq!(
            Options::parse(&s(&["--fake-backend", "/x/s.json"])).unwrap(),
            Options::Run {
                fake_backend: Some(PathBuf::from("/x/s.json"))
            }
        );
        assert_eq!(Options::parse(&s(&["-V"])).unwrap(), Options::Version);
        assert_eq!(Options::parse(&s(&["help"])).unwrap(), Options::Help);
        assert!(Options::parse(&s(&["--fake-backend"])).is_err());
        // Unlike the Mac app there is no LaunchServices noise to ignore.
        assert!(Options::parse(&s(&["-NSFoo"])).is_err());
    }
}
