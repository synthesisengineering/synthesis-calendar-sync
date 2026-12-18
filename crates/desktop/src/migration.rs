mod coverage;

use crate::client::{Job, StartView, Worker, words};
use crate::device_setup::DeviceSetup;
use crate::retirement::Retirement;
use crate::view::{Slot, card, dated_interval, field, human, list, muted, primary, title};
use coverage::Coverage;
use eframe::egui::{self, Context, Ui};
use serde_json::Value;
use std::time::{Duration, Instant};

fn decision_args(action: &str, id: &str, sample: bool) -> Vec<String> {
    let mut out = words(&["migration", action, id]);
    if sample {
        out.push("--sample".into());
    }
    out
}
fn interval(v: &Value) -> String {
    dated_interval(&Slot {
        start: field(v, "start").into(),
        end: field(v, "end").into(),
        all_day: v["all_day"] == true,
        ..Default::default()
    })
}
fn label_input(ui: &mut Ui, label: &str, text: &mut String, hint: &str) {
    let name = ui.label(label).id;
    ui.add(
        egui::TextEdit::singleline(text)
            .hint_text(hint)
            .desired_width(330.),
    )
    .labelled_by(name);
}

#[derive(Default)]
pub struct Migration {
    route: String,
    generation: u64,
    requested: bool,
    report: Option<Value>,
    error: Option<String>,
    coverage_open: bool,
    coverage: Coverage,
    confirm_leave: bool,
    local_name: String,
}
impl Migration {
    pub fn new(view: StartView) -> Self {
        Self {
            coverage_open: matches!(view, StartView::Coverage | StartView::CoverageExample),
            coverage: Coverage::new(matches!(view, StartView::CoverageExample)),
            ..Default::default()
        }
    }
    fn select(&mut self, route: String) {
        if self.route == route {
            return;
        }
        self.route = route;
        self.generation += 1;
        self.requested = false;
        self.report = None;
        self.error = None;
        self.coverage = Coverage::new(false);
    }
    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
    pub fn review_route(&mut self, route: &str, ctx: &Context, worker: &mut Worker) {
        self.select(route.into());
        self.coverage_open = false;
        self.load(ctx, worker);
    }
    pub fn load(&mut self, ctx: &Context, worker: &mut Worker) {
        self.request(ctx, worker, false);
    }
    fn request(&mut self, ctx: &Context, worker: &mut Worker, suggest: bool) {
        if worker
            .pending
            .contains_key(&Job::MigrationReview(self.generation))
            || self.coverage.busy()
        {
            return;
        }
        let mut args = words(&["migration", "review"]);
        args.push(if self.route.is_empty() {
            "--sample".into()
        } else {
            self.route.clone()
        });
        if suggest {
            args.push("--suggest".into());
        }
        self.requested = true;
        self.report = None;
        self.error = None;
        worker.start(
            ctx,
            Job::MigrationReview(self.generation),
            if suggest {
                "Asking the local model to rank review candidates"
            } else {
                "Comparing source and destination"
            },
            args,
            None,
        );
    }
    pub fn accept(&mut self, generation: u64, result: Result<Value, String>) {
        if !self.requested || !self.is_current(generation) {
            return;
        }
        match result {
            Ok(v) => {
                self.coverage.reviewed(&v["baseline"]);
                self.report = Some(v);
            }
            Err(e) => self.error = Some(e),
        }
    }
    pub fn accept_coverage(&mut self, generation: u64, result: Result<Value, String>) {
        if self.is_current(generation)
            && let Some(report) = &self.report
        {
            self.coverage
                .accept(field(report, "route_id"), self.route.is_empty(), result);
        }
    }
    pub fn checked(&self) -> Result<bool, String> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        if self.coverage_open && self.report.is_some() {
            return self.coverage.checked();
        }
        Ok(self.report.as_ref().is_some_and(|v| v["rows"].is_array()))
    }
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        status: &Value,
        worker: &mut Worker,
        retirement: &mut Retirement,
    ) {
        title(
            ui,
            if self.coverage_open {
                "Coverage over time"
            } else {
                "Migration review"
            },
            if self.coverage_open {
                "Compare availability on one destination calendar with a saved baseline."
            } else {
                "Compare one calendar direction while your existing blocker continues to run."
            },
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(!self.coverage_open, "Evidence and decisions")
                .clicked()
            {
                self.coverage_open = false;
                self.coverage.cancel_replace();
            }
            if ui
                .selectable_label(self.coverage_open, "Coverage over time")
                .clicked()
            {
                self.coverage_open = true;
            }
        });
        let mode = &status["migration"];
        if !self.coverage_open
            && let Some(observing) = mode["observation"].as_bool()
        {
            card().show(ui, |ui| {
                ui.strong(if observing {
                    "Observation · read only"
                } else {
                    "Managed mode"
                });
                muted(
                    ui,
                    if observing {
                        "Synthesis Calendar can read events and save local review decisions."
                    } else {
                        "Approved routes can write from the elected sync computer."
                    },
                );
                if observing {
                    if !self.confirm_leave && ui.button("Review leaving observation…").clicked() {
                        self.confirm_leave = true;
                    }
                    if self.confirm_leave {
                        muted(ui, "Leaving observation makes this profile eligible to write. Each route must also be reviewed and authorized.");
                        let standalone = profile_unattached(status);
                        if standalone {
                            if self.local_name.is_empty() {
                                self.local_name = "This computer".into();
                            }
                            label_input(ui, "Name for this sync computer", &mut self.local_name, "This computer");
                            muted(ui, "Single-computer setup keeps its coordination data here. For automatic takeover, first attach your computers to an independent authority under Sync devices.");
                        }
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Stay in observation").clicked() {
                                self.confirm_leave = false;
                            }
                            if ui
                                .add_enabled(
                                    !standalone || !self.local_name.trim().is_empty(),
                                    egui::Button::new(if standalone {
                                        "Set up this computer and leave observation"
                                    } else {
                                        "Leave observation"
                                    }),
                                )
                                .clicked()
                            {
                                let mut args = words(&["migration", "leave", "--confirm"]);
                                if standalone {
                                    args.extend(words(&["--single-computer", self.local_name.trim()]));
                                }
                                worker.start(ui.ctx(), Job::MigrationMode, "Changing calendar mode", args, None);
                                self.confirm_leave = false;
                            }
                        });
                    }
                } else if ui.button("Return to read-only observation").clicked() {
                    worker.start(ui.ctx(), Job::MigrationMode, "Restoring observation", words(&["migration", "observe"]), None);
                }
            });
        }
        let routes = list(status, "routes");
        let label = |r: &Value| {
            format!(
                "{} to {}",
                crate::view::calendar_name(field(r, "from")),
                crate::view::calendar_name(field(r, "to"))
            )
        };
        let chosen = routes
            .iter()
            .find(|r| r["id"] == self.route)
            .map(label)
            .unwrap_or_else(|| "Invented calendars".into());
        ui.horizontal_wrapped(|ui| {
            let mut selected = self.route.clone();
            egui::ComboBox::from_label("Calendar direction").selected_text(chosen).show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, String::new(), "Invented calendars");
                for route in routes {
                    ui.selectable_value(&mut selected, field(route, "id").into(), label(route));
                }
            });
            if self.route != selected {
                self.select(selected);
                retirement.clear();
            }
            if !self.route.is_empty() && routes.iter().any(|row| row["id"] == self.route) {
                retirement.control(ui, &self.route, worker);
            }
            if self.coverage_open {
                if !self.route.is_empty() && (self.report.is_none() || self.error.is_some()) &&
                    ui.add_enabled(!worker.pending.contains_key(&Job::MigrationReview(self.generation)), egui::Button::new("Read this direction")).clicked() {
                    self.load(ui.ctx(), worker);
                }
                return;
            }
            if ui
                .add_enabled(!self.coverage.busy(), egui::Button::new(if self.route.is_empty() {
                    "Review example"
                } else {
                    "Read calendars"
                }))
                .clicked()
            {
                self.load(ui.ctx(), worker);
            }
            if ui.add_enabled(!self.coverage.busy() && !worker.pending.contains_key(&Job::MigrationReview(self.generation)), egui::Button::new("Ask local model")).on_hover_text("Rank up to eight unresolved originals and twelve candidates each using titles and observed evidence on this computer.").clicked() {
                self.request(ui.ctx(), worker, true);
            }
        });
        retirement.details(ui, &self.route);
        if self.route.is_empty() && !self.requested {
            self.load(ui.ctx(), worker);
        }
        if let Some(e) = &self.error {
            ui.label(e);
            if self.coverage_open && self.route.is_empty() && ui.button("Retry example").clicked() {
                self.load(ui.ctx(), worker);
            }
        }
        let Some(report) = &self.report else {
            return;
        };
        if self.coverage_open {
            ui.strong(format!(
                "{} to {}",
                crate::view::calendar_name(field(report, "from")),
                crate::view::calendar_name(field(report, "to"))
            ));
            if self.coverage.ui(ui, &self.route, self.generation, worker) {
                self.load(ui.ctx(), worker);
            }
            return;
        }
        let sample = report["sample"] == true;
        muted(
            ui,
            if sample {
                "Invented events · practice decisions are stored separately."
            } else {
                "Local relationships affect the calendar display. Provider ownership stays with the creating application."
            },
        );
        ui.strong(format!(
            "{} to {}",
            crate::view::calendar_name(field(report, "from")),
            crate::view::calendar_name(field(report, "to"))
        ));
        let advisory = &report["local_suggestions"];
        if advisory["requested"] == true {
            let note = match field(advisory, "state") {
                "unavailable" => {
                    "The local model is unavailable. Open Sync health to set it up.".into()
                }
                "no_candidates" => {
                    "There are no unresolved candidates for the local model to rank.".into()
                }
                state => format!(
                    "{} reviewed {} originals locally. Suggestions require your confirmation.{}{}",
                    field(advisory, "model"),
                    advisory["attempted"],
                    if state == "partial" {
                        " Some requests failed."
                    } else {
                        ""
                    },
                    if advisory["originals_outside_batch"].as_u64().unwrap_or(0) > 0
                        || advisory["candidates_outside_batch"].as_u64().unwrap_or(0) > 0
                    {
                        " This pass covers up to 8 originals and 12 candidates per original."
                    } else {
                        ""
                    }
                ),
            };
            muted(ui, note);
        }
        let summary = report["summary"]
            .as_object()
            .map(|s| {
                s.iter()
                    .map(|(k, v)| format!("{} {}", v, human(k)))
                    .collect::<Vec<_>>()
                    .join("    ·    ")
            })
            .unwrap_or_default();
        muted(ui, summary);
        let mut change: Option<Vec<String>> = None;
        let busy = self.coverage.busy()
            || worker
                .pending
                .contains_key(&Job::MigrationChange(self.generation));
        for (i, row) in list(report, "rows").iter().enumerate() {
            egui::CollapsingHeader::new(format!("{}   ·   {}", field(row, "title"), human(field(row, "state")))).id_salt(("migration-row", field(row, "id"))).default_open(i == 0).show(ui, |ui| {
                muted(ui, interval(row));
                match field(&row["model_suggestion"], "state") {
                    "insufficient_evidence" => {
                        muted(ui, "Local model found insufficient evidence to choose a copy.");
                    }
                    "model_error" => {
                        muted(ui, "Local ranking failed for this original. The observed evidence is available below.");
                    }
                    "outside_batch" => {
                        muted(ui, "This original fell outside the local suggestion batch.");
                    }
                    _ => {}
                }
                for note in list(row, "evidence") {
                    if let Some(note) = note.as_str() {
                        ui.label(note);
                    }
                }
                for candidate in list(row, "candidates") {
                    card().show(ui, |ui| {
                        ui.strong(format!("{}   ·   {}", field(candidate, "title"), human(field(candidate, "kind"))));
                        if row["model_suggestion"]["state"] == "suggested" && row["model_suggestion"]["candidate"] == candidate["id"] {
                            ui.strong("Local model suggestion · review the evidence");
                        }
                        muted(ui, interval(candidate));
                        for why in list(candidate, "evidence") {
                            if let Some(s) = why.as_str() {
                                ui.label(s);
                            }
                        }
                        ui.add_enabled_ui(!busy, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if let Some(relation) = candidate["relation_id"].as_str() {
                                    if ui.button("Undo decision").clicked() {
                                        change = Some(decision_args("undo", relation, sample));
                                    }
                                } else if candidate["can_confirm"] == true {
                                    if ui
                                        .button(if sample {
                                            "Practice grouping"
                                        } else {
                                            "Confirm as a copy"
                                        })
                                        .clicked()
                                    {
                                        change = Some(decision_args("confirm", field(candidate, "id"), sample));
                                    }
                                    if ui.button("Mark as independent").on_hover_text("Treat these as separate meetings during migration review.").clicked() {
                                        change = Some(decision_args("independent", field(candidate, "id"), sample));
                                    }
                                }
                            });
                        });
                    });
                }
            });
        }
        let remaining = list(report, "unmatched_destination");
        if !remaining.is_empty() {
            ui.collapsing(
                format!("Other destination events ({})", remaining.len()),
                |ui| {
                    for row in remaining {
                        ui.label(format!(
                            "{} · {} · {}",
                            field(row, "title"),
                            interval(row),
                            human(field(row, "kind"))
                        ));
                    }
                },
            );
        }
        let decisions = list(report, "relations");
        if !decisions.is_empty() {
            ui.collapsing(format!("Saved decisions ({})", decisions.len()), |ui| {
                for r in decisions {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{} to {} · {}",
                            r["source"].as_str().unwrap_or("Original outside this view"),
                            r["destination"]
                                .as_str()
                                .unwrap_or("Destination outside this view"),
                            human(field(r, "disposition"))
                        ));
                        if ui.add_enabled(!busy, egui::Button::new("Undo")).clicked() {
                            change = Some(decision_args("undo", field(r, "id"), sample));
                        }
                    });
                }
            });
        }
        if let Some(args) = change {
            worker.start(
                ui.ctx(),
                Job::MigrationChange(self.generation),
                "Recording a local review decision",
                args,
                None,
            );
        }
    }
}

fn profile_unattached(status: &Value) -> bool {
    status["coordination"]["attached"].as_bool() == Some(false)
}

#[derive(Default)]
pub struct Devices {
    status: Option<Value>,
    local_profile: Option<Result<Value, String>>,
    requested: Option<Instant>,
    error: Option<String>,
    setup: DeviceSetup,
    awaiting_updated_status: bool,
    target: String,
    confirm: Option<Vec<String>>,
}
impl Devices {
    pub fn accept_profile(&mut self, result: Result<Value, String>) {
        self.local_profile = Some(result);
    }

    pub fn clear_private_fields(&mut self) {
        self.setup.clear_private_fields();
    }

    pub fn accept_pair_code(&mut self, result: Result<Value, String>) {
        self.setup.accept_pair_code(result);
    }

    pub fn refresh_after_change(&mut self) {
        self.clear_private_fields();
        self.awaiting_updated_status = true;
        self.requested = Some(Instant::now());
    }

    pub fn accept(&mut self, result: Result<Value, String>) {
        self.awaiting_updated_status = false;
        match result {
            Ok(v) => {
                self.status = Some(v);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }
    pub fn checked(&self) -> Result<bool, String> {
        if let Some(e) = &self.error {
            let Some(local) = &self.local_profile else {
                return Ok(false);
            };
            if local
                .as_ref()
                .is_ok_and(|p| p["attached"] == true && p["transport"] == "google")
            {
                return Ok(true);
            }
            return Err(e.clone());
        }
        Ok(self.status.as_ref().is_some_and(Value::is_object))
    }
    pub fn ui(&mut self, ui: &mut Ui, profile: &Value, worker: &mut Worker) {
        title(
            ui,
            "Sync devices",
            "Choose which computer maintains your approved calendar directions.",
        );
        let changing = worker.pending.contains_key(&Job::DeviceChange)
            || worker.pending.contains_key(&Job::DeviceGoogleSignIn);
        let refresh = ui
            .add_enabled(!changing, egui::Button::new("Refresh device status"))
            .clicked();
        if !changing
            && (refresh
                || self
                    .requested
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(15)))
        {
            self.requested = Some(Instant::now());
            worker.start(
                ui.ctx(),
                Job::DeviceProfile,
                "Reading the saved device connection",
                words(&["coordination", "profile"]),
                None,
            );
            worker.start(
                ui.ctx(),
                Job::DeviceStatus,
                "Reading sync-device status",
                words(&["coordination", "status"]),
                None,
            );
        }
        ui.ctx().request_repaint_after(Duration::from_secs(15));
        let state = self.status.as_ref().unwrap_or(&profile["coordination"]);
        let saved = self.local_profile.as_ref().and_then(|p| p.as_ref().ok());
        let network_error = self.error.as_deref().or_else(|| state["error"].as_str());
        if let Some(e) = network_error {
            ui.strong("Device coordination needs attention");
            ui.label(e);
        }
        card().show(ui, |ui| {
            let role = field(state, "role");
            let name = state["device"].as_str().or_else(|| saved.and_then(|p| p["device"].as_str())).unwrap_or("This computer");
            ui.strong(if network_error.is_some() {
                format!("{name} · Sync role unverified")
            } else if role.is_empty() {
                "Checking this device".into()
            } else {
                format!("{} · {}", name, human(role))
            });
            match state["transport"].as_str() {
                Some("google") => { ui.label("Connected through Google · encrypted private document"); }
                Some("ssh") => { ui.label("Connected through SSH"); }
                Some("local") => { ui.label("Connected through a local authority folder"); }
                _ => {}
            }
            let expired = matches!((state["expires"].as_i64(),state["authority_time"].as_i64()),(Some(e),Some(t)) if e<=t);
            let holder = state["holder"].as_str();
            if network_error.is_some() {
                if let Some(last) = holder { ui.label(format!("Last reported writer: {last}")); }
            } else if expired && holder.is_some() {
                ui.label(format!("Previous writer: {} · lease expired", holder.unwrap_or_default()));
            } else {
                ui.label(format!("Current writer: {}", holder.unwrap_or("No confirmed writer")));
            }
            for (key, label) in [("expires", "Lease expires"), ("last_progress", "Last successful progress"), ("gap_since", "Coverage unverified since")] {
                if let Some(when) = state[key].as_i64().filter(|&t| t > 0).and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
                    ui.label(format!("{label}: {}", when.with_timezone(&chrono::Local).format("%b %-d, %H:%M:%S %Z")));
                }
            }
            if let Some(pending) = state["pending"].as_u64() {
                ui.label(format!("Pending operations: {pending}"));
            }
            if !state["conflict"].is_null() {
                ui.strong("Competing requests need a writer choice.");
                ui.label(state["conflict"].to_string());
            }
            if profile["migration"]["observation"] == true {
                muted(ui, "Observation is active. Sync devices can monitor coverage.");
            }
        });
        let waiting = worker.pending.contains_key(&Job::DeviceStatus);
        let inconsistent = saved.is_some_and(|p| {
            p["attached"] == true
                && (state["attached"] != true || p["transport"] != state["transport"])
        });
        let verified = self.error.is_none()
            && state["error"].is_null()
            && state["attached"].is_boolean()
            && !inconsistent;
        let request = if self.awaiting_updated_status {
            muted(ui, "Checking the updated connection…");
            None
        } else if verified {
            self.setup.ui(
                ui,
                state,
                changing || waiting,
                worker.pending.contains_key(&Job::DevicePairCode),
            )
        } else {
            self.setup.reconnect(ui, saved, changing)
        };
        if let Some(request) = request {
            if request.args.get(1).is_some_and(|action| action == "attach") {
                self.confirm = Some(request.args);
            } else {
                self.confirm = None;
                request.start(ui.ctx(), worker);
            }
        }
        if !verified || self.awaiting_updated_status {
            self.confirm = None;
            return;
        }
        if state["attached"] == true {
            ui.collapsing("Enrollment and writer handoff", |ui| {
            muted(ui, "Enrollment permits automatic standby takeover. A handoff explicitly chooses the next writer.");
            if !list(state, "devices").is_empty() {
                egui::ComboBox::from_label("Registered computers")
                    .selected_text(if self.target.is_empty() {
                        "Choose a computer"
                    } else {
                        &self.target
                    })
                    .show_ui(ui, |ui| {
                        for device in list(state, "devices") {
                            let name = field(device, "device");
                            ui.selectable_value(&mut self.target, name.into(), name);
                        }
                    });
            }
            label_input(ui, "Registered device name", &mut self.target, "Device to enroll or choose");
            ui.add_enabled_ui(!self.target.trim().is_empty(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Enroll standby…").clicked() {
                        self.confirm = Some(words(&["coordination", "enroll", self.target.trim()]));
                    }
                    if ui.button("Choose writer…").clicked() {
                        self.confirm = Some(words(&["coordination", "handback", self.target.trim()]));
                    }
                });
            });
            if state["attached"] == true {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Restore shared route settings…").clicked() {
                        self.confirm = Some(words(&["coordination", "pull"]));
                    }
                    if state["enrolled"] == true && ui.button("Request sync role…").clicked() {
                        self.confirm = Some(words(&["coordination", "claim"]));
                    }
                });
            }
        });
        }
        if let Some(args) = self.confirm.clone() {
            card().show(ui, |ui| {
                let name = args
                    .get(if args[1] == "attach" {
                        3
                    } else {
                        2
                    })
                    .map_or("", String::as_str);
                ui.strong(match args[1].as_str() {
                    "attach" => format!("Attach {name} as a viewer?"),
                    "enroll" => format!("Allow {name} to take over automatically?"),
                    "pull" => "Replace this profile’s route settings and migration decisions with the authority’s approved copy?".into(),
                    "claim" => "Request the sync role for this computer?".into(),
                    _ => format!("Make {name} responsible for approved sync routes?"),
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.confirm = None;
                    }
                    if primary(ui, "Confirm device choice", !worker.pending.contains_key(&Job::DeviceChange)) {
                        worker.start(ui.ctx(), Job::DeviceChange, "Updating sync responsibility", args, None);
                        self.confirm = None;
                    }
                });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_replies_do_not_cross_calendar_directions() {
        let mut review = Migration::default();
        review.select("current".into());
        let stale = review.generation;
        review.select("another".into());
        review.select("current".into());
        review.requested = true;
        review.accept(stale, Ok(serde_json::json!({"rows":[]})));
        assert!(!review.checked().unwrap());
        review.accept(review.generation, Ok(serde_json::json!({"rows":[]})));
        assert!(review.checked().unwrap());
        review.accept_coverage(stale, Err("An old route reply".into()));
        assert!(review.coverage.checked().unwrap());
        assert_eq!(
            decision_args("confirm", "e", true),
            words(&["migration", "confirm", "e", "--sample"])
        );
        assert_eq!(
            decision_args("undo", "r", false),
            words(&["migration", "undo", "r"])
        );
    }
}
