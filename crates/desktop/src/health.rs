use crate::view::{self, card, field, list, muted};
use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, Color32, RichText, Ui};
use serde_json::Value;

// Status replies contain both account configuration and time-limited evidence.
// Keep the configuration for the open agenda. Never treat a failed read or a
// refresh attempt as new evidence, even before the first poll after sleep.
#[derive(Default)]
pub struct Reading {
    read_at: Option<i64>,
    until: Option<i64>,
    pub problem: Option<&'static str>,
}

const INCOMPLETE: &str = "The sync report is incomplete. Refresh health to read it again.";
const EXPIRED: &str = "The last sync report has expired. Refresh health to check again.";

impl Reading {
    pub fn receive(&mut self, result: Result<Value, String>, now: i64) -> Result<Value, String> {
        let status = result.inspect_err(|_| {
            self.problem = Some("Couldn’t read the sync report. Refresh health to try again.");
        })?;
        if !["accounts", "routes", "local_workers"].iter().all(|key| {
            status[*key]
                .as_array()
                .is_some_and(|rows| rows.iter().all(Value::is_object))
        }) {
            self.problem = Some(INCOMPLETE);
            return Err(INCOMPLETE.into());
        }
        let deadline = match deadline(&status, now) {
            Ok(d) => d,
            Err(reason) => {
                self.problem = Some(reason);
                return Err(reason.into());
            }
        };
        self.read_at = Some(now);
        self.until = deadline;
        self.problem = None;
        self.expire(now);
        Ok(status)
    }

    pub fn expire(&mut self, now: i64) {
        if self.problem.is_none()
            && (self.read_at.is_some_and(|at| now < at) || self.until.is_some_and(|end| now >= end))
        {
            self.problem = Some(EXPIRED);
        }
    }

    pub fn evidence<'a>(&self, status: &'a Value) -> &'a Value {
        if self.problem.is_some() {
            &Value::Null
        } else {
            status
        }
    }

    pub fn summary(&self, status: &Value) -> String {
        self.problem.map_or_else(|| summary(status), str::to_owned)
    }

    pub fn show_problem(&self, ui: &mut Ui, status: &Value) -> bool {
        let Some(reason) = self.problem else {
            return false;
        };
        card().show(ui, |ui| {
            ui.strong("Coverage unconfirmed");
            ui.label(reason);
            if let Some(previous) = paired(status).filter(|p| p["checked_at"].is_string()) {
                muted(
                    ui,
                    format!(
                        "Last known primary check · {}",
                        when(&previous["checked_at"])
                    ),
                );
            }
            if let Some(at) = self.read_at.and_then(|t| DateTime::from_timestamp(t, 0)) {
                muted(
                    ui,
                    format!("Last report read · {}", view::local_stamp(&at.to_rfc3339())),
                );
            }
            muted(
                ui,
                "Your calendar stays open. Refreshing reads reports without running sync.",
            );
        });
        true
    }
}

// Match the worker's 15-minute freshness window, bounded by the primary
// lease. Rereading the same report must never extend that window.
fn deadline(status: &Value, now: i64) -> Result<Option<i64>, &'static str> {
    let mut until = None::<i64>;
    let fresh_until = |stamp: &Value| {
        let at = DateTime::parse_from_rfc3339(stamp.as_str().ok_or(INCOMPLETE)?)
            .map_err(|_| INCOMPLETE)?
            .timestamp();
        if at > now {
            return Err(
                "The sync report is ahead of this computer. Check the clocks and refresh health.",
            );
        }
        Ok(at + 900)
    };
    let jobs = list(status, "local_workers");
    for job in jobs {
        let state = job["state"].as_str().ok_or(INCOMPLETE)?;
        // A failed, paused or stale report has its own remedy. Never replace it
        // with a generic timeout just because the retained timestamps are old.
        if !matches!(state, "current" | "standby_attention" | "review") {
            continue;
        }
        let mut end = fresh_until(&job["checked_at"])?;
        if field(job, "kind") == "paired" && state == "current" {
            let devices = list(job, "devices");
            let routes = job["routes"].as_array().ok_or(INCOMPLETE)?;
            if jobs.len() != 1
                || devices.len() != 2
                || !matches!(job["primary"].as_str(), Some("Home" | "Travel"))
                || !devices
                    .iter()
                    .all(|d| matches!(d["name"].as_str(), Some("Home" | "Travel")))
                || !devices.iter().any(|d| {
                    d["state"] == "primary"
                        && d["name"] == job["primary"]
                        && d["at"] == job["checked_at"]
                })
                || !devices
                    .iter()
                    .any(|d| d["state"] == "standby" && d["name"] != job["primary"])
                || job["directions"].as_u64() != Some(routes.len() as u64)
                || job["healthy"] != job["directions"]
                || job["missing"] != 0
                || job["duplicates"] != 0
                || routes.iter().any(|route| route["state"] != "current")
            {
                return Err(INCOMPLETE);
            }
            let lease =
                DateTime::parse_from_rfc3339(field(job, "expires")).map_err(|_| INCOMPLETE)?;
            end = end.min(lease.timestamp());
            for mac in devices {
                end = end.min(fresh_until(&mac["at"])?);
            }
        }
        until = Some(until.map_or(end, |prior| prior.min(end)));
    }
    Ok(until)
}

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
    if let Some(pair) = paired(status) {
        let owner = pair["primary"]
            .as_str()
            .map_or_else(|| "Primary unconfirmed".into(), |s| format!("{s} primary"));
        return format!("{owner} · {}", headline(pair));
    }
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

pub fn paired(status: &Value) -> Option<&Value> {
    list(status, "local_workers")
        .iter()
        .find(|r| r["kind"] == "paired")
}

fn report_state(pair: &Value) -> &str {
    let state = field(pair, "state");
    if state == "settings_pending"
        && pair["holds"].is_null()
        && list(pair, "devices").iter().any(|m| m["state"] == "failed")
    {
        return "failed";
    }
    state
}

fn headline(pair: &Value) -> String {
    let n = list(pair, "routes").len();
    match report_state(pair) {
        "no_directions" => "No active sync directions".into(),
        "settings_pending" => "Waiting for both Macs to check the new settings".into(),
        "current" if n == 0 => "Only protected time is active".into(),
        "current" if n == 1 => "One direction is up to date".into(),
        "current" => format!("All {n} directions are up to date"),
        "standby_attention" => format!(
            "{} of {n} directions verified · Check both Macs",
            count(pair, "healthy")
        ),
        "review" => format!(
            "{} of {n} directions verified · Review needed",
            count(pair, "healthy")
        ),
        "conflict" => "The two Macs disagree about the primary".into(),
        "pending" => "Waiting for a calendar to confirm a change".into(),
        "failed" => "A scheduled check failed".into(),
        "paused" => "Sync is paused".into(),
        "stale" | "expired" => "The last check is overdue".into(),
        "checking" => "Waiting for the next full calendar check".into(),
        _ => "Waiting for a current primary report".into(),
    }
}

fn when(value: &Value) -> String {
    let Some(t) = value
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    else {
        return "No report yet".into();
    };
    let local = t.with_timezone(&Local);
    let now = Local::now();
    let age = now.signed_duration_since(local).num_seconds();
    let relative = match age {
        ..0 => "Check clock".to_string(),
        0..60 => "Just now".into(),
        60..3600 => format!("{} min ago", age / 60),
        3600..86400 => format!("{} hr ago", age / 3600),
        _ => format!("{} days ago", age / 86400),
    };
    let format = if now.date_naive() == local.date_naive() {
        "%-I:%M:%S %p"
    } else {
        "%b %-d, %-I:%M %p"
    };
    format!("{} · {relative}", local.format(format))
}

fn mac_card(ui: &mut Ui, mac: &Value) {
    let state = field(mac, "state");
    let role = match state {
        "primary" => "Primary",
        "standby" => "Standby",
        "checking" => "Checking",
        "failed" => "Check failed",
        "stale" | "expired" => "Check overdue",
        "invalid" => "Check clock",
        "paused" => "Paused",
        "pending" => "Pending change",
        "conflict" => "Conflict",
        "previous" => "Previous check",
        _ => "Waiting for report",
    };
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(field(mac, "name")).size(19.).strong());
            if mac["here"] == true {
                muted(ui, "This Mac");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (fill, ink) = match state {
                    "primary" => (view::PINE, Color32::WHITE),
                    "standby" => (view::WASH, view::PINE),
                    _ => (
                        Color32::from_rgb(255, 241, 220),
                        Color32::from_rgb(128, 65, 18),
                    ),
                };
                egui::Frame::new()
                    .fill(fill)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.label(RichText::new(role).color(ink).strong());
                    });
            });
        });
        muted(ui, "Last check-in");
        ui.label(when(&mac["at"]));
    });
}

fn show_pair(ui: &mut Ui, pair: &Value) {
    let ok = pair["state"] == "current";
    let color = if ok {
        view::PINE
    } else {
        Color32::from_rgb(136, 67, 23)
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(headline(pair))
                .color(color)
                .size(19.)
                .strong(),
        );
        if let Some(primary) = pair["primary"].as_str() {
            ui.strong(format!("· {primary} primary"));
        }
    });
    let devices = list(pair, "devices");
    ui.add_space(4.);
    if devices.len() == 2 && ui.available_width() >= 565. {
        ui.columns(2, |cols| {
            for (col, mac) in cols.iter_mut().zip(devices) {
                mac_card(col, mac);
            }
        });
    } else {
        for mac in devices {
            mac_card(ui, mac);
        }
    }
    if !ok {
        let help = match report_state(pair) {
            "failed" => {
                "The last check could not confirm coverage. Keep the jobs running. Check again after the next five-minute pass."
            }
            "settings_pending" => {
                "The Macs reported different sync settings. Wait for both to check the same version before changing any directions."
            }
            "standby_attention" => {
                "The primary checked coverage. The other Mac has not confirmed standby. Check whether it is awake, signed in and receiving iCloud Drive updates."
            }
            "pending" | "checking" => {
                "The next completed primary pass will confirm coverage. Keep the current sync jobs running."
            }
            "review" => {
                "Review the affected destination before making changes. Directions to the same calendar share a coverage check."
            }
            "conflict" => {
                "Wait for both Macs to report the same writer. Do not start another sync job."
            }
            "paused" => "The paired workers are observing only.",
            _ => {
                "Coverage is unconfirmed. Check that both Macs are signed in, online and receiving iCloud Drive updates."
            }
        };
        ui.label(help);
    }
    ui.add_space(4.);
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Busy time").strong().size(18.));
            if let Some(n) = pair["holds"].as_u64() {
                muted(ui, format!("{n} managed blocks · Next 30 days"));
            }
        });
        for route in list(pair, "routes") {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!(
                    "{} to {}",
                    field(route, "from"),
                    field(route, "to")
                ));
                let state = field(route, "state");
                let label = match state {
                    "current" => "Up to date",
                    "gap" => "Gap found",
                    "pending" => "Pending",
                    "review" => "Review needed",
                    _ => "Unconfirmed",
                };
                if let Some(n) = route["holds"].as_u64() {
                    let unit = if route["shared"] == true {
                        "combined"
                    } else {
                        "blocks"
                    };
                    muted(ui, format!("{n} {unit}"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    badge(ui, state == "current", label)
                });
            });
        }
        if pair["checked_at"].is_string() {
            ui.separator();
            muted(
                ui,
                format!(
                    "Coverage checked {} · {} protected times covered once",
                    when(&pair["checked_at"]),
                    count(pair, "protected")
                ),
            );
            muted(
                ui,
                format!(
                    "{} gaps · {} new duplicates · {} returned copies · {} seconds overlapping",
                    count(pair, "missing"),
                    count(pair, "duplicates"),
                    count(pair, "returned"),
                    count(pair, "overlap_seconds")
                ),
            );
            if pair["unresolved"].is_number() || pair["gap_minutes"].is_number() {
                ui.label(format!(
                    "{} awaiting a decision · {} excluded · {} unprotected minutes",
                    count(pair, "unresolved"),
                    count(pair, "excluded"),
                    count(pair, "gap_minutes")
                ));
                if pair["unresolved"].as_u64().unwrap_or_default() > 0 {
                    muted(
                        ui,
                        "Open Review reservations below to decide what needs protection.",
                    );
                }
            }
            if pair["review"] != 0 || pair["delayed"] != 0 {
                ui.label(format!(
                    "iCloud · {} to review · {} awaiting confirmation",
                    count(pair, "review"),
                    count(pair, "delayed")
                ));
            }
        }
    });
    muted(
        ui,
        "Both Macs check every five minutes. Times are local. Combined counts include all sources and count once per destination.",
    );
    ui.collapsing("How automatic failover works",|ui|{
        if let Some(t)=pair["expires"].as_str(){
            ui.label(format!("Last reported lease ends {}",view::local_stamp(t)));
        }
        ui.label("Only the primary writes. After 15 minutes without renewal, the other Mac can take over on its next successful check. A handoff waits for pending writes to settle. Refresh reads reports only.");
    });
}

pub fn local(ui: &mut Ui, status: &Value) {
    if let Some(pair) = paired(status) {
        show_pair(ui, pair);
        return;
    }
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
    fn a_failed_check_takes_precedence_over_missing_settings() {
        let status = json!({"local_workers":[{"kind":"paired","state":"settings_pending",
          "devices":[{"name":"Home","state":"failed"},{"name":"Travel","state":"expired"}]}]});
        assert_eq!(
            summary(&status),
            "Primary unconfirmed · A scheduled check failed"
        );
        let mut ui = Screen::new();
        ui.frame(None, |ui, _| local(ui, &status));
        assert!(ui.has("Check failed"));
        assert!(ui.has("A scheduled check failed"));
    }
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

#[cfg(test)]
mod paired_tests {
    use super::*;
    use crate::test_ui::Screen;
    use serde_json::json;
    #[test]
    fn displays_both_devices_seven_directions_and_a_stale_warning() {
        let mut status = json!({"local_workers":[{"kind":"paired","primary":"Travel","state":"current","healthy":7,"directions":7,"holds":14,
            "devices":[{"name":"Home","state":"standby","at":"2027-03-16T17:02:01Z"},{"name":"Travel","state":"primary","here":true,"at":"2027-03-16T17:03:04Z"}],
            "routes":[{"from":"A","to":"B","state":"current"},{"from":"B","to":"A","state":"current"},{"from":"A","to":"C","state":"current","shared":true,"holds":3},{"from":"B","to":"C","state":"current","shared":true,"holds":3},{"from":"C","to":"A","state":"current"},{"from":"C","to":"B","state":"current"},{"from":"A","to":"iCloud","state":"current"}]}]});
        let mut ui = Screen::new();
        ui.frame(None, |ui, _| local(ui, &status));
        for expected in [
            "Home",
            "Travel",
            "This Mac",
            "Standby",
            "Primary",
            "Last check-in",
            "A to B",
            "B to A",
            "B to C",
            "A to C",
            "C to A",
            "C to B",
            "All 7 directions are up to date",
            "A to iCloud",
            "14 managed blocks",
            "3 combined",
        ] {
            assert!(ui.has(expected), "{expected}");
        }
        assert!(!ui.has("Scheduled on this Mac"));
        assert!(summary(&status).contains("Travel primary"));
        status["local_workers"][0]["state"] = json!("stale");
        status["local_workers"][0]["primary"] = Value::Null;
        assert!(summary(&status).contains("overdue"));
        assert!(!summary(&status).contains("up to date"));
    }
}
