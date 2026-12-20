use serde_json::Value;
use std::process::Command;
#[test]
fn calendar_collapses_only_verified_copies_and_preserves_overlaps() {
    let result = invoke(&[
        "--json",
        "agenda",
        "--sample",
        "--from",
        "2027-03-15",
        "--days",
        "7",
    ]);
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), 9);
    let count = rows
        .iter()
        .map(|r| r["copies"].as_array().unwrap().len())
        .sum::<usize>();
    assert_eq!(count, 18);
    let family = rows
        .iter()
        .find(|r| r["title"] == "School band instrument fitting")
        .unwrap();
    assert!(
        family["copies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["title"] == "Ask first — family commitment")
    );
    assert!(rows.iter().any(|r| r["all_day"] == true));
    assert!(
        rows.iter()
            .any(|r| r["title"] == "Draw the gallery floor plan")
    );
    let empty = invoke(&[
        "--json",
        "agenda",
        "--sample",
        "--from",
        "2027-02-01",
        "--days",
        "1",
    ]);
    assert!(empty["items"].as_array().unwrap().is_empty());
}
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
        ("icloud/home", "Ask first — family commitment"),
        ("google/studio", "May book over — focus time"),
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
fn google_demo_stored_events_and_viewers_are_separate() {
    use std::collections::BTreeSet;
    let temp = tempfile::tempdir().unwrap();
    let absent = temp.path().join("not-created");
    let mut ids = BTreeSet::new();
    let approved = [
        "Ask first — family commitment",
        "May book over — focus time",
        "Ask if needed — flexible",
        "Busy",
        "Busy",
        "Busy",
    ];
    let starts = ["09:00", "10:00", "12:30", "13:30", "13:45", "15:00"];
    let ends = ["09:45", "11:30", "13:00", "14:00", "14:15", "15:30"];
    for audience in [
        None,
        Some("unapproved"),
        Some("incomplete"),
        Some("approved"),
        Some("withdrawn"),
    ] {
        for view in ["calendar", "titles", "free-busy"] {
            let mut args = vec![
                "--data-dir",
                absent.to_str().unwrap(),
                "--json",
                "demo",
                "--google-view",
                view,
            ];
            if let Some(choice) = audience {
                args.extend(["--google-audience", choice]);
            }
            let data = invoke(&args);
            assert!(!absent.exists());
            let text = data.to_string();
            for (_, original, _) in calendar_sync_core::sample::source_events("normal") {
                assert!(!text.contains(&original.title));
                assert!(original.notes.is_empty() || !text.contains(&original.notes));
            }
            let rich = audience == Some("approved") && view != "free-busy";
            if !rich {
                for guidance in &approved[..3] {
                    assert!(!text.contains(guidance));
                }
            }
            let rows = data["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 6);
            for (i, r) in rows.iter().enumerate() {
                assert_eq!(r["busy"], true);
                assert_eq!(r["title"], if rich { approved[i] } else { "Busy" });
                assert_eq!(r["start"], format!("2027-03-16T{}:00-04:00", starts[i]));
                assert_eq!(r["end"], format!("2027-03-16T{}:00-04:00", ends[i]));
                assert_eq!(r.as_object().unwrap().len(), 5);
            }
            if view == "calendar" {
                let stored = data["google_events"].as_array().unwrap();
                assert_eq!(stored.len(), 6);
                let mut current = BTreeSet::new();
                for (e, r) in stored.iter().zip(rows) {
                    assert_eq!(e["transparency"], "opaque");
                    assert_eq!(e["summary"], r["title"]);
                    assert!(current.insert(e["id"].as_str().unwrap().to_owned()));
                    for key in ["start", "end"] {
                        let stamp = |x: &Value| {
                            chrono::DateTime::parse_from_rfc3339(x.as_str().unwrap()).unwrap()
                        };
                        assert_eq!(stamp(&e[key]["dateTime"]), stamp(&r[key]));
                    }
                    assert_eq!(e.as_object().unwrap().len(), 6);
                }
                if ids.is_empty() {
                    ids = current;
                } else {
                    assert_eq!(current, ids);
                }
            } else {
                assert!(data.get("google_events").is_none());
                assert!(!text.contains("summary") && !text.contains("source_ref"));
            }
        }
    }
}

#[test]
fn service_preview_works_with_the_calendar_database_offline() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("no account data");
    let preview = invoke(&[
        "--data-dir",
        path.to_str().unwrap(),
        "--json",
        "service",
        "install",
        "--dry-run",
    ]);
    assert_eq!(preview["dry_run"], true);
    // Workspace feature unification can also select the Store provider through the desktop.
    if calendar_sync_providers::STORE_EDITION {
        assert_eq!(preview["requires_consent"], true);
        assert_eq!(preview["active_while_open"], true);
        assert_eq!(preview["service"], "SMAppService.mainAppService");
        let result = Command::new(env!("CARGO_BIN_EXE_synthesis-calendar-sync"))
            .args([
                "--data-dir",
                path.to_str().unwrap(),
                "--json",
                "service",
                "install",
            ])
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("built-in startup controls"));
    }
    assert!(!path.exists());
}
#[test]
fn empty_install_roundtrips_status_and_declines_unknown_routes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_str().unwrap();
    let v = invoke(&["--data-dir", path, "status", "--json"]);
    assert_eq!(v["routes"], serde_json::json!([]));
    assert_eq!(v["local_workers"], serde_json::json!([]));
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

#[test]
fn build_reports_the_calendar_and_coordination_modes_separately() {
    let root = tempfile::tempdir().unwrap();
    let status = invoke(&[
        "--data-dir",
        root.path().to_str().unwrap(),
        "--json",
        "status",
    ]);
    let pilot = cfg!(feature = "google-coordination-pilot");
    let disposable = cfg!(feature = "disposable-providers");
    assert_eq!(
        status["build_mode"],
        if pilot {
            "google_coordination_pilot"
        } else if disposable {
            "disposable"
        } else {
            "standard"
        }
    );
    assert_eq!(status["disposable_providers"], disposable);
    assert_eq!(status["disposable_calendars"], pilot || disposable);
}

#[cfg(any(
    feature = "disposable-providers",
    feature = "google-coordination-pilot"
))]
#[test]
fn fixture_cli_rejects_calendar_credentials_before_prompting() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["connect", "google", "--name", "invented"][..],
        &["connect", "outlook", "--name", "invented"],
        &["connect", "icloud", "--name", "invented"],
        &["authorize-writes", "invented"],
        &["authorize-readers", "invented"],
        &["disconnect", "invented"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_synthesis-calendar-sync"))
            .arg("--data-dir")
            .arg(root.path())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("credential changes are disabled")
        );
    }
}

#[test]
fn pilot_profile_cannot_be_mistaken_for_an_installed_profile() {
    let root = tempfile::tempdir().unwrap();
    let cli = || Command::new(env!("CARGO_BIN_EXE_synthesis-calendar-sync"));
    if cfg!(feature = "google-coordination-pilot") {
        let output = cli().args(["status", "--json"]).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("--data-dir"));
        std::fs::write(root.path().join("state.sqlite"), b"existing installation").unwrap();
        let output = cli()
            .arg("--data-dir")
            .arg(root.path())
            .args(["status", "--json"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("already contains a calendar database")
        );
        assert_eq!(
            std::fs::read(root.path().join("state.sqlite")).unwrap(),
            b"existing installation"
        );
        let profile = root.path().join("pilot");
        let args = profile.to_str().unwrap();
        invoke(&["--data-dir", args, "--json", "status"]);
        assert!(profile.join(".google-coordination-pilot").is_file());
        for action in ["install", "uninstall"] {
            let output = cli()
                .args(["--data-dir", args, "service", action])
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("Use watch"));
        }
    } else {
        std::fs::write(root.path().join(".google-coordination-pilot"), []).unwrap();
        let output = cli()
            .arg("--data-dir")
            .arg(root.path())
            .arg("status")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("pilot build"));
        assert!(!root.path().join("state.sqlite").exists());
    }
}
