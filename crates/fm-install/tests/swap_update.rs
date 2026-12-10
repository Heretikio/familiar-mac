//! The atomic swap (renamex_np with RENAME_SWAP) and update's refusals.

mod common;

use std::path::Path;
use std::process::Command;

use common::Rig;
use fm_install::fake::FakeRunner;
use fm_install::sys::{Fs, RealFs};
use fm_install::{Opts, install, update};

#[test]
fn renamex_swap_exchanges_two_folders() {
    let rig = Rig::new("swap-raw", FakeRunner::new());
    let a = rig.root.join("a");
    let b = rig.root.join("b");
    std::fs::create_dir_all(a.join("inner")).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("inner/file"), "A").unwrap();
    std::fs::write(b.join("file"), "B").unwrap();
    RealFs.swap(&a, &b).unwrap();
    assert_eq!(std::fs::read_to_string(b.join("inner/file")).unwrap(), "A");
    assert_eq!(std::fs::read_to_string(a.join("file")).unwrap(), "B");
    assert!(RealFs.swap(&a, &rig.root.join("missing")).is_err());
}

#[test]
fn swap_install_puts_the_new_copy_in_place_and_the_old_one_in_the_trash() {
    let rig = Rig::new("swap-install", FakeRunner::new().passthrough("ditto"));
    let installed = rig.installed_app();
    rig.make_bundle(&installed, "old");
    let built = rig
        .root
        .join("repo/target/bundle/prod/Familiar for Mac.app");
    rig.make_bundle(&built, "new");

    install::swap_install(&rig.ctx(), &built).unwrap();

    assert_eq!(
        std::fs::read_to_string(installed.join("Contents/marker")).unwrap(),
        "new"
    );
    let staging = rig.home.join("Applications/.familiar-mac-staging");
    assert_eq!(
        rig.trash.items(),
        vec![staging.join("Familiar for Mac.app")]
    );
    let trashed = rig.trash.dir().join("1-Familiar for Mac.app");
    assert_eq!(
        std::fs::read_to_string(trashed.join("Contents/marker")).unwrap(),
        "old"
    );
    assert!(!staging.exists(), "the empty staging folder is removed");
    assert!(rig.fs.writes().iter().any(|w| w.starts_with("swap ")));
    assert!(rig.runner.ran("ditto "));
    // The built copy is untouched.
    assert!(built.join("Contents/marker").exists());
}

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("/usr/bin/git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// A bare origin and a clone `a` with one commit, both in the rig's scratch.
fn repos(rig: &Rig) -> (std::path::PathBuf, std::path::PathBuf) {
    let origin = rig.root.join("origin.git");
    let a = rig.root.join("a");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-q"]);
    git(&rig.root, &["clone", "-q", origin.to_str().unwrap(), "a"]);
    std::fs::write(a.join("README"), "one\n").unwrap();
    git(&a, &["add", "README"]);
    git(&a, &["commit", "-q", "-m", "one"]);
    git(&a, &["push", "-q", "origin", "HEAD:main"]);
    git(&a, &["branch", "-q", "--set-upstream-to=origin/main"]);
    (origin, a)
}

fn update_rig(name: &str) -> Rig {
    let rig = Rig::new(name, FakeRunner::new().passthrough("git"));
    rig.make_bundle(&rig.installed_app(), "installed");
    rig
}

#[test]
fn update_refuses_a_dirty_checkout() {
    let rig = update_rig("update-dirty");
    let (_origin, a) = repos(&rig);
    std::fs::write(a.join("README"), "changed\n").unwrap();
    let o = Opts {
        repo: Some(a.clone()),
        ..Opts::default()
    };
    assert_eq!(update::run(&rig.ctx(), &o), 1);
    let t = rig.text();
    assert!(t.contains("has local changes"), "{t}");
    assert!(t.contains("stash"), "{t}");
    assert!(!rig.runner.ran(&format!("git -C {} pull", a.display())));
    assert!(!rig.runner.ran("bundle.sh"));
    assert!(rig.fs.writes().is_empty());
}

#[test]
fn update_refuses_a_non_fast_forward() {
    let rig = update_rig("update-diverged");
    let (origin, a) = repos(&rig);
    // Someone else pushes a commit...
    git(&rig.root, &["clone", "-q", origin.to_str().unwrap(), "b"]);
    let b = rig.root.join("b");
    std::fs::write(b.join("OTHER"), "b\n").unwrap();
    git(&b, &["add", "OTHER"]);
    git(&b, &["commit", "-q", "-m", "from b"]);
    git(&b, &["push", "-q", "origin", "HEAD:main"]);
    // ...while this checkout has a commit of its own.
    std::fs::write(a.join("MINE"), "a\n").unwrap();
    git(&a, &["add", "MINE"]);
    git(&a, &["commit", "-q", "-m", "local"]);

    let o = Opts {
        repo: Some(a.clone()),
        ..Opts::default()
    };
    assert_eq!(update::run(&rig.ctx(), &o), 1);
    let t = rig.text();
    assert!(t.contains("git pull --ff-only failed"), "{t}");
    assert!(t.contains("diverged"), "{t}");
    assert!(
        rig.runner
            .ran(&format!("git -C {} pull --ff-only", a.display()))
    );
    assert!(!rig.runner.ran("bundle.sh"));
    assert!(rig.fs.writes().is_empty());
    assert!(rig.trash.items().is_empty());
}

#[test]
fn update_dry_run_writes_nothing() {
    let rig = update_rig("update-dry");
    let (_origin, a) = repos(&rig);
    let o = Opts {
        repo: Some(a.clone()),
        dry_run: true,
        ..Opts::default()
    };
    assert_eq!(update::run(&rig.ctx(), &o), 0);
    assert!(!rig.runner.ran(&format!("git -C {} pull", a.display())));
    assert!(rig.fs.writes().is_empty());
}

#[test]
fn real_fs_write_never_widens_the_mode_of_a_config() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new("write-mode", FakeRunner::new());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

    // A new file holds config that may carry secrets: owner only.
    let fresh = rig.root.join("agent/mcp.json");
    RealFs.write(&fresh, b"{}").unwrap();
    assert_eq!(mode(&fresh), 0o600);

    // An existing file keeps its mode, wider or narrower.
    let shared = rig.root.join("agent/shared.json");
    std::fs::write(&shared, "{}").unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o644)).unwrap();
    RealFs.write(&shared, b"{\"a\":1}").unwrap();
    assert_eq!(mode(&shared), 0o644);
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "{\"a\":1}");

    // A leftover temporary file from a crash does not lend its mode.
    let tmp = rig
        .root
        .join(format!("agent/.mcp.json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, "old").unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o666)).unwrap();
    RealFs.write(&fresh, b"{\"b\":2}").unwrap();
    assert_eq!(mode(&fresh), 0o600);
    assert!(!tmp.exists());
}
