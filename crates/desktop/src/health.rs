use crate::view::{self, card, field, list, muted};
use chrono::{DateTime, Utc};
use eframe::egui::{Color32, Ui};
use serde_json::Value;

fn worker_state(row: &Value) -> (&'static str, &'static str) {
    match field(row, "state") {
        "current" => ("Last check passed", ""),
        "review" => (
            "Review needed",
            "Check the overlapping times before adding or removing any blocks. A review item may already be covered.",
        ),
        "returned_copy" => (
            "Copy detected",
            "Another calendar may have copied a hold back. Inspect the other blocking rules before restarting sync.",
        ),
        "paused" => (
            "Paused",
            "Existing holds remain in place. Review this direction in its own setup before restarting.",
        ),
        "stale" => (
            "Check overdue",
            "Check that this Mac is awake, signed in and online. Refresh after the next five-minute cycle.",
        ),
        "blocked" => (
            "Sync stopped",
            "Check the existing connection and the last confirmed block. Do not start a second writer.",
        ),
        "access" => (
            "Calendar access needed",
            "Check the existing worker’s access in System Settings.",
        ),
        "waiting" => (
            "Waiting for a scheduled check",
            "A preview or an unapproved direction does not confirm ongoing coverage.",
        ),
        _ => (
            "No verified report",
            "Check the installed worker. Its local report is missing, unreadable or invalid.",
        ),
    }
}

fn count(v: &Value, key: &str) -> String {
    v[key]
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| "—".into())
}

fn age(at: &str, now: i64) -> Option<i64> {
    let seconds = now.checked_sub(DateTime::parse_from_rfc3339(at).ok()?.timestamp())?;
    (seconds >= 0).then_some(seconds)
}

fn badge(ui: &mut Ui, ok: bool, label: &str) {
    ui.colored_label(
        if ok {
            view::PINE
        } else {
            Color32::from_rgb(138, 67, 23)
        },
        label,
    );
}

pub fn summary(status: &Value) -> String {
    let jobs = list(status, "local_workers");
    if jobs.iter().any(|row| {
        matches!(
            field(row, "state"),
            "returned_copy" | "access" | "blocked" | "unavailable"
        )
    }) {
        return "Check sync before making changes. A job stopped or its report is unavailable."
            .to_owned();
    }
    if jobs.iter().any(|row| row["stale"] == true) {
        return "A sync report is overdue. Coverage may have changed.".to_owned();
    }
    if jobs
        .iter()
        .any(|row| matches!(field(row, "state"), "paused" | "waiting"))
    {
        return "A job is paused or waiting for its first scheduled check.".to_owned();
    }
    let directions = jobs
        .iter()
        .filter_map(|row| row["directions"].as_u64())
        .fold(0u64, u64::saturating_add);
    let noun = if directions == 1 {
        "direction"
    } else {
        "directions"
    };
    let review = if jobs.iter().any(|row| row["state"] == "review") {
        " · Review needed"
    } else {
        ""
    };
    format!("This Mac · {directions} {noun} · Busy only{review}")
}

pub fn local(ui: &mut Ui, status: &Value) {
    let workers = list(status, "local_workers");
    if workers.is_empty() {
        return;
    }
    ui.add_space(6.);
    ui.heading("Scheduled on this Mac");
    muted(
        ui,
        "These jobs check the next 30 days every five minutes while this Mac is awake, online and signed in. They reserve Busy time only. Device handoff and the startup controls below apply only to account routes.",
    );
    for row in workers {
        ui.add_space(6.);
        card().show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            let google=field(row,"kind")=="google-group";
            let (label,help)=worker_state(row);
            ui.horizontal_wrapped(|ui|{
                ui.strong(if google {"Google calendars"} else {"Personal calendar to iCloud"});
                badge(ui,row["state"]=="current",label);
            });
            if let Some(at)=row["checked_at"].as_str(){
                muted(ui,format!("Last report · {}",view::local_stamp(at)));
            }
            if row["stale"]==true && row["state"]!="stale" {
                badge(ui,false,"No fresh report in 15 minutes. Counts are from the last check.");
            }
            if google && row["holds"].is_number(){
                ui.label(format!("{} directions · {} managed blocks · {} of {} protected times covered once",count(row,"directions"),count(row,"holds"),count(row,"covered_once"),count(row,"protected")));
                muted(ui,format!("{} missing intervals · {} new duplicates · {} returned copies · {} seconds of overlap",count(row,"missing"),count(row,"duplicates"),count(row,"returned"),count(row,"overlap_seconds")));
                muted(ui,"Google may show the destination account as creator. No source title or booking instructions are copied.");
            } else if !google && row["kept"].is_number(){
                ui.label(format!("{} kept · {} to review · {} pending confirmation",count(row,"kept"),count(row,"review"),count(row,"delayed")));
            }
            if !help.is_empty(){ui.label(help);}
        });
    }
    ui.add_space(10.);
}

pub fn routes(ui: &mut Ui, status: &Value) {
    let routes = list(status, "routes");
    if routes.is_empty() {
        return;
    }
    ui.heading("Account routes");
    let now = Utc::now().timestamp();
    for row in routes {
        ui.add_space(5.);
        let record = &row["health"];
        let at = field(record, "at");
        let state = field(record, "state");
        let observation = status["migration"]["observation"] == true;
        let label = if !row["enabled"].as_bool().unwrap_or(false) {
            "Paused"
        } else if observation {
            "Observing only"
        } else if state == "blocked" {
            "Blocked · check the route"
        } else if state == "pending_readback" {
            "Awaiting provider confirmation"
        } else if state == "audience_changed" {
            "Reader access changed · review shared titles"
        } else if state == "never_synced" {
            "Waiting for the first check"
        } else if age(at, now).is_none_or(|n| n >= 900) {
            "Check overdue · verify the sync computer"
        } else if state == "generic_fallback" {
            "Busy only · check the local model"
        } else if state == "current" {
            "Last check passed"
        } else {
            "Check the route"
        };
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong(format!("{} to {}", field(row, "from"), field(row, "to")));
            badge(ui, label == "Last check passed", label);
            if !at.is_empty() {
                muted(ui, format!("Last report · {}", view::local_stamp(at)));
            }
        });
    }
    ui.add_space(8.);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;
    use serde_json::json;

    #[test]
    fn summary_distinguishes_schedule_from_failed_or_old_reports() {
        let mut data = json!({"local_workers":[{"state":"current","directions":4},{"state":"review","directions":1}]});
        assert_eq!(
            summary(&data),
            "This Mac · 5 directions · Busy only · Review needed"
        );
        data["local_workers"][0]["stale"] = json!(true);
        assert!(summary(&data).contains("overdue"));
        data["local_workers"][1]["state"] = json!("returned_copy");
        assert!(summary(&data).contains("stopped"));
    }
    #[test]
    fn shows_protection_and_keeps_separate_workers_distinct() {
        let data = json!({"local_workers":[{"kind":"google-group","state":"current","directions":4,"holds":16,"protected":7,"covered_once":7,"missing":0,"duplicates":0,"returned":0,"overlap_seconds":0},
            {"kind":"personal-direction","state":"review","kept":14,"review":3,"delayed":0,"stale":true}]});
        let mut screen = Screen::new();
        screen.frame(None, |ui, _| local(ui, &data));
        assert!(screen.has("7 of 7 protected times covered once"));
        assert!(screen.has("3 to review"));
        assert!(screen.has("No fresh report"));
        assert!(screen.has("destination account as creator"));
    }

    #[test]
    fn shows_blocked_and_outdated_routes_without_provider_text() {
        let data = json!({"routes":[{"from":"A","to":"B","enabled":true,"health":{"at":"2020-01-01T00:00:00Z","state":"current"}},
            {"from":"B","to":"A","enabled":true,"health":{"state":"blocked","message":"private title"}}]});
        let mut screen = Screen::new();
        screen.frame(None, |ui, _| routes(ui, &data));
        assert!(screen.has("Check overdue"));
        assert!(screen.has("Blocked"));
        assert!(!screen.has("private title"));
        assert_eq!(age("1970-01-01T00:00:00Z", 900), Some(900));
        assert_eq!(age("1970-01-01T00:00:01Z", 0), None);
    }
}
