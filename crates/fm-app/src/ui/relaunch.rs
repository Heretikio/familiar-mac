//! Relaunch as a new instance (DESIGN 3.2 rule 3): the same as
//! `open -n -g -j <own bundle>`, through `NSWorkspaceOpenConfiguration` with
//! `createsNewApplicationInstance` and without activation. A plain `open`
//! could find the already-registered wrong instance and leave nothing running.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSError, NSString, NSURL};

/// Environment variables a relaunched instance keeps (scratch paths in tests).
pub fn passed_env() -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(k, _)| k == "HOME" || k.starts_with("FAMILIAR_"))
        .collect()
}

/// This process's app bundle, when it runs from one.
pub fn own_bundle() -> Option<PathBuf> {
    let p = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
    (p.extension().is_some_and(|e| e == "app")).then_some(p)
}

/// The bundle's `Contents/Resources`, when running from a bundle.
pub fn resources_dir() -> Option<PathBuf> {
    own_bundle()?;
    NSBundle::mainBundle()
        .resourcePath()
        .map(|p| PathBuf::from(p.to_string()))
}

/// Starts a new instance of `bundle` with `args` and `env`, without
/// activating it. Returns the new pid.
pub fn open_new_instance(
    bundle: &Path,
    args: &[String],
    env: &[(String, String)],
    timeout: Duration,
) -> Result<i32, String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&bundle.to_string_lossy()));
    let config = NSWorkspaceOpenConfiguration::configuration();
    config.setCreatesNewApplicationInstance(true);
    config.setActivates(false);
    config.setAddsToRecentItems(false);
    let ns_args: Vec<_> = args.iter().map(|a| NSString::from_str(a)).collect();
    config.setArguments(&NSArray::from_retained_slice(&ns_args));
    let keys: Vec<_> = env.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let vals: Vec<_> = env.iter().map(|(_, v)| NSString::from_str(v)).collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    config.setEnvironment(&NSDictionary::from_retained_objects(&key_refs, &vals));
    let (tx, rx) = mpsc::channel::<Result<i32, String>>();
    let block = RcBlock::new(move |app: *mut NSRunningApplication, err: *mut NSError| {
        // SAFETY: the pointers are valid for the duration of the callback (or null).
        let r = unsafe {
            match (app.as_ref(), err.as_ref()) {
                (Some(a), _) => Ok(a.processIdentifier()),
                (None, Some(e)) => Err(e.localizedDescription().to_string()),
                (None, None) => Err("no application and no error".to_string()),
            }
        };
        let _ = tx.send(r);
    });
    NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
        &url,
        &config,
        Some(&block),
    );
    rx.recv_timeout(timeout)
        .map_err(|_| format!("no answer from LaunchServices in {timeout:?}"))?
}
