//! Exercise the CLI-to-CLI authority transport with three real, independent profile directories.
use serde_json::Value;
use std::{path::Path, process::Command};
fn invoke(profile: &Path, args: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_synthesis-calendar-sync"))
        .args(["--json", "--data-dir"])
        .arg(profile)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}
#[test]
fn independent_profile_processes_restore_policy_and_obey_an_explicit_transfer() {
    let root = tempfile::tempdir().unwrap();
    let authority = root.path().join("independent authority");
    let first = root.path().join("first device");
    let second = root.path().join("second device");
    // Workspace feature unification can also select the Store provider through the desktop.
    if calendar_sync_providers::STORE_EDITION {
        for name in ["home", "travel"] {
            let output = Command::new(env!("CARGO_BIN_EXE_synthesis-calendar-sync"))
                .args(["--json", "--data-dir"])
                .arg(root.path().join(name))
                .args(["coordination", "attach", "--device", name, "--local"])
                .arg(&authority)
                .output()
                .unwrap();
            assert!(!output.status.success());
            let message: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(
                message["error"],
                "Paired workers are unavailable in the App Store app."
            );
            assert!(!authority.exists());
            assert!(!root.path().join(name).exists());
        }
        return;
    }
    for (name, dir) in [("home", &first), ("travel", &second)] {
        let state = invoke(
            dir,
            &[
                "coordination",
                "attach",
                "--device",
                name,
                "--local",
                authority.to_str().unwrap(),
            ],
        );
        assert_eq!(state["role"], "viewer");
        assert_eq!(state["observing"], true);
    }
    invoke(&first, &["coordination", "enroll", "home"]);
    invoke(&first, &["coordination", "enroll", "travel"]);
    invoke(&first, &["migration", "leave", "--confirm"]);
    invoke(&second, &["coordination", "pull"]);
    invoke(&second, &["migration", "leave", "--confirm"]);
    let elected = invoke(&first, &["coordination", "claim"]);
    assert_eq!(elected["holder"], "home");
    let transferred = invoke(&first, &["coordination", "handback", "travel"]);
    assert_eq!(transferred["holder"], "travel");
    assert!(transferred["generation"].as_i64() > elected["generation"].as_i64());
    let returned = invoke(&first, &["sync"]);
    assert_eq!(returned["coordination"]["role"], "standby");
    assert_eq!(returned["coordination"]["holder"], "travel");
    assert!(returned["coordination"]["conflict"].is_null());
    let contested = invoke(&first, &["coordination", "claim"]);
    assert_eq!(contested["conflict"]["requester"], "home");
    assert_eq!(contested["holder"], "travel");
    let kept = invoke(&second, &["coordination", "handback", "travel"]);
    assert!(kept["conflict"].is_null());
    assert_eq!(kept["generation"], transferred["generation"]);
    assert!(invoke(&first, &["sync"])["coordination"]["conflict"].is_null());
    invoke(&second, &["migration", "observe"]);
    assert_eq!(invoke(&first, &["sync"])["observation"], true);
}
