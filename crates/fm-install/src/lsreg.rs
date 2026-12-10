//! LaunchServices registrations from `lsregister -dump` (DESIGN 3.2 rule 4):
//! a stale copy of the bundle id somewhere else (an old build, the Trash)
//! is how `open -b` would start the wrong app, so doctor wants exactly one
//! registration outside the Trash, at the installed path.

/// Paths of every bundle registered with exactly `bundle_id`.
pub fn registrations(dump: &str, bundle_id: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut path: Option<String> = None;
    let mut id: Option<String> = None;
    let mut flush = |path: &mut Option<String>, id: &mut Option<String>| {
        if let (Some(p), Some(i)) = (path.take(), id.take())
            && i == bundle_id
        {
            found.push(p);
        }
        *path = None;
        *id = None;
    };
    for line in dump.lines() {
        if line.starts_with("--------") {
            flush(&mut path, &mut id);
            continue;
        }
        if let Some(v) = line.strip_prefix("path:") {
            // `path:   /Applications/X.app (0x1234)`
            let v = v.trim();
            let v = match v.rfind(" (0x") {
                Some(i) if v.ends_with(')') => &v[..i],
                _ => v,
            };
            path = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("identifier:") {
            id = Some(v.trim().to_string());
        }
    }
    flush(&mut path, &mut id);
    found
}

/// Whether a registered path is in a Trash.
pub fn in_trash(path: &str) -> bool {
    path.contains("/.Trash/") || path.contains("/.Trashes/")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "\
--------------------------------------------------------------------------------
bundle id:                  Familiar for Mac (0x1a)
path:                       /Users/u/Applications/Familiar for Mac.app (0x9680)
name:                       Familiar for Mac
identifier:                 io.heretik.familiar-mac
--------------------------------------------------------------------------------
bundle id:                  Familiar for Mac (dev) (0x1b)
path:                       /Users/u/git/familiar-mac/target/bundle/dev/Familiar for Mac (dev).app (0x9681)
identifier:                 io.heretik.familiar-mac.dev
--------------------------------------------------------------------------------
bundle id:                  Familiar for Mac (0x1c)
path:                       /Users/u/.Trash/Familiar for Mac.app (0x9682)
identifier:                 io.heretik.familiar-mac
--------------------------------------------------------------------------------
type id:                    public.data (0x2)
identifier:                 io.heretik.familiar-mac
";

    #[test]
    fn finds_exact_ids_and_strips_the_handle() {
        let r = registrations(DUMP, "io.heretik.familiar-mac");
        assert_eq!(
            r,
            vec![
                "/Users/u/Applications/Familiar for Mac.app",
                "/Users/u/.Trash/Familiar for Mac.app"
            ]
        );
        let outside: Vec<_> = r.iter().filter(|p| !in_trash(p)).collect();
        assert_eq!(outside.len(), 1);
        assert_eq!(registrations(DUMP, "io.heretik.familiar-mac.dev").len(), 1);
    }
}
