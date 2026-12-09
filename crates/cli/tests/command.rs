use serde_json::Value;
use std::process::Command;
fn invoke(args: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_synthesis-calendar-sync"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}
#[test]
fn first_visit_runs_without_accounts_or_a_state_directory() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("absent");
    let v = invoke(&["--data-dir", target.to_str().unwrap(), "--json", "demo"]);
    assert!(!target.exists());
    assert_eq!(v["invented"], true);
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 18);
    for (name, label) in [
        (
            "icloud/home",
            "Family commitment — please ask before booking",
        ),
        ("google/studio", "Focus time — may book over"),
    ] {
        assert!(rows.iter().any(|r| r["source"] == name
            && r["destination"] == "outlook/scheduling-desk"
            && r["title"] == label));
    }
    let v = invoke(&["--json", "demo", "--scenario", "outage"]);
    assert!(
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["title"] == "Busy")
    );
}
#[test]
fn empty_install_roundtrips_status_and_declines_unknown_routes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_str().unwrap();
    let v = invoke(&["--data-dir", path, "status", "--json"]);
    assert_eq!(v["routes"], serde_json::json!([]));
    let v = invoke(&["--json", "--data-dir", path, "sync"]);
    assert_eq!(v["synced"], serde_json::json!([]));
    let err = Command::new(env!("CARGO_BIN_EXE_synthesis-calendar-sync"))
        .args([
            "--json",
            "--data-dir",
            path,
            "enable",
            "imaginary",
            "--approval",
            "guess",
        ])
        .output()
        .unwrap();
    assert!(!err.status.success());
    assert!(String::from_utf8_lossy(&err.stderr).contains("Route not found"));
}
