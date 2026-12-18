//! Local scheduled reports only. No calendar, coordinator or launchd operations.
use chrono::DateTime;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const MAX_REPORT: u64 = 32 * 1024;
const STALE_AFTER: i64 = 15 * 60;

fn private(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

pub(super) fn read_json(dir: &Path, name: &str) -> Option<Value> {
    let parent = dir.symlink_metadata().ok()?;
    if !parent.is_dir() || !private(&parent) {
        return None;
    }
    let path = dir.join(name);
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || !private(&meta) || meta.len() > MAX_REPORT {
        return None;
    }
    let data = fs::read(path).ok()?;
    serde_json::from_slice(&data).ok()
}

fn google(report: &Value) -> Option<Value> {
    let stage = report["stage"].as_u64()?;
    if stage == 0 && report["waiting"] == true {
        return Some(json!({"state":"waiting","directions":0}));
    }
    let labels: &[&str] = match stage {
        1 => &["third"],
        2 => &["personal", "work", "third"],
        _ => return None,
    };
    let data = &report["review"];
    let protected = data["protected"]["count"].as_u64()?;
    let covered = data["protected"]["covered_once"].as_u64()?;
    if covered > protected {
        return None;
    }
    let mut totals = [0u64; 5];
    for label in labels {
        for (total, field) in totals.iter_mut().zip([
            "owned",
            "missing",
            "new_duplicate_count",
            "return_copies",
            "owned_overlap_seconds",
        ]) {
            *total = total.checked_add(data[*label][field].as_u64()?)?;
        }
    }
    let [holds, missing, duplicates, returns, overlap] = totals;
    let state = if returns > 0 {
        "returned_copy"
    } else if protected != covered || missing != 0 || duplicates != 0 || overlap != 0 {
        "review"
    } else {
        "current"
    };
    Some(json!({"state":state, "directions":stage*2, "holds":holds,
        "missing":missing,"duplicates":duplicates,"returned":returns,"overlap_seconds":overlap,
        "protected":protected, "covered_once":covered}))
}

fn personal(report: &Value) -> Option<Value> {
    if !report["enabled"].as_bool()? {
        return Some(json!({"state":"paused","directions":0}));
    }
    let review = report["review"].as_u64()?;
    let delayed = report["delayed"].as_u64()?;
    let kept = report["kept"].as_u64()?;
    Some(
        json!({"state":if review>0 {"review"} else {"current"}, "directions":1,
        "kept":kept,"review":review,"delayed":delayed}),
    )
}

fn summary(kind: &str, report: Value, now: i64) -> Option<Value> {
    let at = report["at"].as_i64()?;
    let age = now.checked_sub(at)?;
    if age < 0 || at <= 0 {
        return None;
    }
    let mut out = if !report["error"].is_null() {
        // Never pass through exception text. Even an unexpected provider error
        // can contain a calendar address, event title or access token.
        let state = match report["error"].as_str() {
            Some("paused") => "paused",
            Some("unexpected copy: another calendar copied a managed hold") => "returned_copy",
            Some("access") => "access",
            _ => "blocked",
        };
        json!({"state":state})
    } else if report["mode"] == "pause" {
        json!({"state":"paused","directions":0})
    } else if report["mode"] != "sync" {
        json!({"state":"waiting"})
    } else if kind == "google-group" {
        google(&report)?
    } else {
        personal(&report)?
    };
    out["kind"] = json!(kind);
    out["checked_at"] = json!(DateTime::from_timestamp(at, 0)?.to_rfc3339());
    out["stale"] = json!(age >= STALE_AFTER);
    if age >= STALE_AFTER && out["state"] == "current" {
        out["state"] = json!("stale");
    }
    Some(out)
}

pub fn reports(base: &Path, now: i64) -> Vec<Value> {
    // Retired jobs keep their files for recovery. Once paired, even a broken
    // report must not make these old jobs look like current writers.
    if let Some(row) = crate::paired_health::report(base, now) {
        return vec![row];
    }
    ["google-group", "personal-direction"]
        .into_iter()
        .filter_map(|kind| {
            let dir = base.join(kind);
            if matches!(dir.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
                return None;
            }
            Some(
                read_json(&dir, "status.json")
                    .and_then(|report| summary(kind, report, now))
                    .unwrap_or_else(|| json!({"kind":kind,"state":"unavailable"})),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn google_report() -> Value {
        let row = json!({"owned":5,"missing":0,"new_duplicate_count":0,"return_copies":0,"owned_overlap_seconds":0});
        json!({"mode":"sync","at":1000,"approval":"private-digest","stage":2,
            "review":{"personal":row,"work":row,"third":row,"protected":{"count":7,"covered_once":7}}})
    }
    #[test]
    fn coverage_is_complete_or_requires_review() {
        let mut g = google_report();
        let result = summary("google-group", g.clone(), 1030).unwrap();
        assert_eq!(result["directions"], 4);
        assert_eq!(result["holds"], 15);
        assert_eq!(result["covered_once"], 7);
        assert_eq!(result["state"], "current");
        assert!(!result.to_string().contains("private-digest"));
        assert_eq!(
            summary("google-group", g.clone(), 1900).unwrap()["state"],
            "stale"
        );
        g["review"]["protected"]["covered_once"] = json!(6);
        assert_eq!(
            summary("google-group", g.clone(), 1030).unwrap()["state"],
            "review"
        );
        g["review"]["work"]["return_copies"] = json!(1);
        assert_eq!(
            summary("google-group", g.clone(), 1030).unwrap()["state"],
            "returned_copy"
        );
        g["review"]["work"] = Value::Null;
        assert!(summary("google-group", g.clone(), 1030).is_none());
        g["stage"] = json!(1);
        assert_eq!(summary("google-group", g, 1030).unwrap()["directions"], 2);
    }

    #[test]
    fn private_errors_and_clock_skew_do_not_claim_success() {
        let mut data = json!({"mode":"sync","at":500,"enabled":true,"kept":6,"delayed":1,"review":3,"digest":"confidential"});
        assert!(summary("personal-direction", data.clone(), 499).is_none());
        let review = summary("personal-direction", data.clone(), 502).unwrap();
        assert_eq!(review["state"], "review");
        assert!(!review.to_string().contains("confidential"));
        data["error"] = json!("user@example.invalid");
        let err = summary("personal-direction", data, 600).unwrap();
        assert_eq!(err["state"], "blocked");
        assert!(!err.to_string().contains("example"));
        let paused = json!({"mode":"sync","at":1000,"error":"paused"});
        assert_eq!(
            summary("google-group", paused, 1001).unwrap()["state"],
            "paused"
        );
    }

    #[test]
    fn missing_or_invalid_report_never_reads_the_group_file() {
        let root = tempfile::tempdir().unwrap();
        assert!(reports(root.path(), 1001).is_empty());
        let dir = root.path().join("google-group");
        fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let data = dir.join("group.json");
        fs::write(&data, google_report().to_string()).unwrap();
        assert_eq!(reports(root.path(), 1001)[0]["state"], "unavailable");
        #[cfg(unix)]
        {
            let path = dir.join("status.json");
            std::os::unix::fs::symlink(&data, &path).unwrap();
            assert_eq!(reports(root.path(), 1001)[0]["state"], "unavailable");
        }
        let personal = root.path().join("personal-direction");
        fs::create_dir(&personal).unwrap();
        let status = personal.join("status.json");
        fs::write(&status, r#"{"mode":"sync","enabled":false,"at":1000}"#).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&personal, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&status, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(reports(root.path(), 1001)[1]["state"], "paused");
    }
}
