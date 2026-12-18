use crate::client::{Job, Worker, words};
use crate::view::{self, card, human, local_stamp, muted, primary};
use chrono::{DateTime, Local, NaiveDate};
use eframe::egui::{self, RichText, Ui};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    Save { replace: bool },
    Compare { scenario: bool },
}

impl Action {
    fn args(self, route: &str) -> Option<Vec<String>> {
        let mut args = words(&[
            "migration",
            match self {
                Self::Save { .. } => "baseline",
                Self::Compare { .. } => "compare",
            },
            if route.is_empty() { "--sample" } else { route },
        ]);
        match self {
            Self::Save { replace: true } => args.push("--replace".into()),
            Self::Compare { scenario: true } if route.is_empty() => {
                args.push("--simulate-unblock".into())
            }
            Self::Compare { scenario: true } => return None,
            _ => (),
        }
        Some(args)
    }
}

#[derive(Deserialize)]
struct Window {
    start: String,
    end: String,
    start_date: Option<String>,
    end_date_exclusive: Option<String>,
    timezone: Option<String>,
}

impl Window {
    fn label(&self) -> String {
        let zone = self.timezone.as_deref().filter(|name| !name.is_empty());
        let date =
            |value: &Option<String>| NaiveDate::parse_from_str(value.as_deref()?, "%Y-%m-%d").ok();
        if let (Some(first), Some(last)) = (
            date(&self.start_date),
            date(&self.end_date_exclusive).and_then(|d| d.pred_opt()),
        ) && first <= last
        {
            let mut days = first.format("%b %-d, %Y").to_string();
            if first != last {
                days.push_str(&format!(" through {}", last.format("%b %-d, %Y")));
            }
            return format!(
                "Observation window · {days} · {}",
                zone.unwrap_or("Baseline time zone unavailable")
            );
        }
        let stamp = |value: &str| {
            DateTime::parse_from_rfc3339(value)
                .map(|t| t.format("%b %-d, %Y at %H:%M %:z").to_string())
                .unwrap_or_else(|_| value.to_owned())
        };
        let zone = zone
            .map(|z| format!(" · Baseline zone {z}"))
            .unwrap_or_default();
        format!(
            "Observation window · {} to {} (exclusive end){zone}",
            stamp(&self.start),
            stamp(&self.end)
        )
    }
}

#[derive(Deserialize)]
struct Baseline {
    saved_at: String,
    occurrence_count: usize,
    window: Window,
}

#[derive(Deserialize)]
struct Reading {
    state: String,
    start: String,
    end: String,
    all_day: bool,
    matched_blocks: usize,
    possible_blocks: usize,
    independent_events: usize,
}

#[derive(Deserialize)]
struct Change {
    id: String,
    title: Option<String>,
    before: Option<Reading>,
    after: Option<Reading>,
    change: String,
    destination_changes: DestinationChanges,
}

#[derive(Deserialize)]
struct DestinationChanges {
    added: usize,
    removed: usize,
    changed: usize,
}

#[derive(Deserialize)]
struct Summary {
    unchanged: usize,
    added: usize,
    removed: usize,
    moved: usize,
    coverage_changed: usize,
}

#[derive(Deserialize)]
struct Comparison {
    changes: Vec<Change>,
    summary: Summary,
    simulated_unblock: bool,
    compared_at: Option<String>,
}

#[derive(Default)]
pub(super) struct Coverage {
    baseline: Option<Baseline>,
    comparison: Option<Comparison>,
    pending: Option<Action>,
    error: Option<String>,
    scenario: bool,
    load_saved: bool,
    replace_prompt: bool,
    show_unchanged: bool,
}

impl Coverage {
    pub fn new(scenario: bool) -> Self {
        Self {
            scenario,
            load_saved: true,
            ..Self::default()
        }
    }

    pub fn reviewed(&mut self, baseline: &Value) {
        self.comparison = None;
        self.replace_prompt = false;
        self.error = None;
        self.baseline = None;
        self.load_saved = true;
        if !baseline.is_null() {
            match serde_json::from_value(baseline.clone()) {
                Ok(data) => self.baseline = Some(data),
                Err(_) => self.error = Some("This baseline could not be read. Reload its status using matching desktop and CLI versions.".into()),
            }
        }
    }

    pub fn checked(&self) -> Result<bool, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        Ok(self.pending.is_none() && (self.baseline.is_none() || self.comparison.is_some()))
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn cancel_replace(&mut self) {
        self.replace_prompt = false;
    }

    fn request(
        &mut self,
        ui: &Ui,
        worker: &mut Worker,
        generation: u64,
        route: &str,
        action: Action,
    ) {
        if self.busy()
            || worker
                .pending
                .contains_key(&Job::MigrationChange(generation))
        {
            return;
        }
        let Some(args) = action.args(route) else {
            return;
        };
        self.error = None;
        self.pending = Some(action);
        self.comparison = None;
        self.replace_prompt = false;
        self.load_saved = false;
        worker.start(
            ui.ctx(),
            Job::MigrationCoverage(generation),
            match action {
                Action::Save { .. } => "Saving the local availability baseline",
                Action::Compare { scenario: true } => "Comparing the invented scenario",
                Action::Compare { scenario: false } => "Reading coverage for the saved time window",
            },
            args,
            None,
        );
    }

    pub fn accept(&mut self, route_id: &str, sample: bool, reply: Result<Value, String>) {
        let Some(action) = self.pending.take() else {
            return;
        };
        let accepted = reply.and_then(|data| {
            if data["route_id"] != route_id || data["sample"] != sample || data["provider_writes"].as_u64() != Some(0) {
                return Err("The response did not verify a read-only result for this direction. Reload its status and retry.".into());
            }
            let shape_error = |_| "The installed command returned a different coverage format. Reinstall matching desktop and CLI versions.".to_string();
            let baseline = serde_json::from_value(data["baseline"].clone()).map_err(shape_error)?;
            if let Action::Compare { scenario } = action {
                let comparison: Comparison = serde_json::from_value(data).map_err(shape_error)?;
                if scenario != comparison.simulated_unblock {
                    return Err("Unexpected comparison scenario. Refresh this direction.".into());
                }
                self.comparison = Some(comparison);
            } else {
                self.load_saved = true;
            }
            self.baseline = Some(baseline);
            Ok(())
        });
        self.error = accepted.err();
    }

    pub fn ui(&mut self, ui: &mut Ui, route: &str, generation: u64, worker: &mut Worker) -> bool {
        let sample = route.is_empty();
        let enabled = !self.busy()
            && !worker
                .pending
                .contains_key(&Job::MigrationChange(generation));
        let mut action = None;
        let mut reload = false;
        let mut replace = false;
        if self.error.is_some() {
            card().show(ui, |ui| {
                ui.label(self.error.as_deref().unwrap_or_default());
                if ui.button("Reload baseline status").clicked() {
                    reload = true;
                }
            });
        }
        if let Some(baseline) = &self.baseline {
            card().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong("Saved baseline");
                    muted(ui, format!("{} · {}", local_stamp(&baseline.saved_at), count(baseline.occurrence_count, "occurrence")));
                });
                muted(ui, baseline.window.label());
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(enabled, egui::Button::new("Compare current coverage")).clicked() {
                        self.scenario = false;
                        action = Some(Action::Compare { scenario: false });
                    }
                    if sample && ui.add_enabled(enabled, egui::Button::new("Try a blocker disappearing")).clicked() {
                        self.scenario = true;
                        action = Some(Action::Compare { scenario: true });
                    }
                    if ui.add_enabled(enabled, egui::Button::new("Replace baseline…")).clicked() { self.replace_prompt = true; }
                });
                if self.replace_prompt {
                    ui.separator();
                    ui.label("Replace this saved baseline with a new reading? Future comparisons will use the new reading.");
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Keep saved baseline").clicked() { self.replace_prompt = false; }
                        replace = primary(ui, "Replace saved baseline", enabled);
                    });
                }
            });
            if replace {
                action = Some(Action::Save { replace: true });
            } else if self.load_saved && enabled && action.is_none() {
                action = Some(Action::Compare {
                    scenario: self.scenario && sample,
                });
            }
        } else if self.error.is_none() {
            card().show(ui, |ui| {
                ui.heading("Save the starting coverage");
                muted(ui, if sample {
                    "Save a local baseline of the invented calendars. Then compare it with a scenario in which a former blocker disappears."
                } else {
                    "Save this reading while the existing blocker is running. Compare again after changing that blocker. Synthesis Calendar reads the same time window both times."
                });
                if primary(ui, "Save baseline", enabled) { action = Some(Action::Save { replace: false }); }
            });
        }
        if let Some(action) = action {
            self.request(ui, worker, generation, route, action);
        }
        if let Some(result) = &self.comparison {
            result.render(ui, sample, &mut self.show_unchanged);
        } else {
            muted(
                ui,
                "Baseline and comparison use zero provider writes. Times are local to this computer.",
            );
        }
        reload
    }
}

fn count(n: usize, singular: &str) -> String {
    format!("{n} {singular}{}", if n == 1 { "" } else { "s" })
}

fn state_label(state: &str) -> String {
    match state {
        "uncovered" => "No matching busy block",
        "verified_synthesis" => "Verified Synthesis block",
        "confirmed_legacy" => "Confirmed existing copy",
        "possible_duplicate" => "Possible duplicate blocks",
        "needs_review" => "Coverage needs review",
        "stale" => "Block time differs",
        "upstream_copy" => "Confirmed upstream copy",
        "possible_notion_copy" => "Possible Notion Calendar copy · sync paused for this entry",
        _ => return human(state),
    }
    .into()
}

fn change_label(change: &str) -> String {
    match change {
        "added" => "New occurrence",
        "removed" => "Occurrence left the window",
        "moved" => "Time changed",
        "coverage_changed" => "Coverage changed",
        "unchanged" => "Unchanged",
        _ => return human(change),
    }
    .into()
}

impl Reading {
    fn times(&self) -> String {
        if self.all_day
            && let (Ok(start), Ok(end)) = (
                NaiveDate::parse_from_str(&self.start, "%Y-%m-%d"),
                NaiveDate::parse_from_str(&self.end, "%Y-%m-%d"),
            )
        {
            let last = end.pred_opt().unwrap_or(start);
            return if last <= start {
                format!("{} · All day", start.format("%b %-d, %Y"))
            } else {
                format!(
                    "{} – {} · All day",
                    start.format("%b %-d, %Y"),
                    last.format("%b %-d, %Y")
                )
            };
        }
        if let (Ok(a), Ok(b)) = (
            DateTime::parse_from_rfc3339(&self.start),
            DateTime::parse_from_rfc3339(&self.end),
        ) {
            let (a, b) = (a.with_timezone(&Local), b.with_timezone(&Local));
            if a.date_naive() == b.date_naive() && a.offset() == b.offset() {
                return format!(
                    "{} · {}–{}",
                    a.format("%b %-d, %Y"),
                    a.format("%H:%M"),
                    b.format("%H:%M")
                );
            }
            if a.offset() != b.offset() {
                return format!(
                    "{} – {}",
                    a.format("%b %-d, %Y · %H:%M %:z"),
                    b.format("%b %-d, %Y · %H:%M %:z")
                );
            }
        }
        format!("{} – {}", local_stamp(&self.start), local_stamp(&self.end))
    }
}

fn reading(ui: &mut Ui, heading: &str, side: Option<&Reading>) {
    ui.strong(heading);
    let Some(side) = side else {
        muted(ui, "Absent from this reading");
        return;
    };
    ui.label(state_label(&side.state));
    muted(ui, side.times());
    let mut evidence = vec![];
    if side.matched_blocks > 0 {
        evidence.push(count(side.matched_blocks, "confirmed busy block"));
    }
    if side.possible_blocks > 0 {
        evidence.push(count(side.possible_blocks, "possible block"));
    }
    if side.independent_events > 0 {
        evidence.push(count(side.independent_events, "independent event"));
    }
    if evidence.is_empty() {
        evidence.push("0 confirmed busy blocks".into());
    }
    muted(ui, evidence.join(" · "));
}

impl Comparison {
    fn render(&self, ui: &mut Ui, sample: bool, show_unchanged: &mut bool) {
        ui.add_space(3.);
        let (heading, note) = if self.simulated_unblock {
            (
                "Fictional scenario",
                "The second reading simulates the disappearance of one existing availability block.",
            )
        } else if sample {
            (
                "Invented calendar comparison",
                "Both readings use the invented calendars on this computer.",
            )
        } else {
            (
                "Current coverage",
                "The second reading uses the current source and destination for the saved window.",
            )
        };
        ui.label(RichText::new(heading).strong().color(view::PINE).size(20.0));
        muted(ui, note);
        let s = &self.summary;
        ui.horizontal_wrapped(|ui| {
            for (n, name) in [
                (s.coverage_changed, "coverage changed"),
                (s.moved, "moved"),
                (s.added, "added"),
                (s.removed, "removed"),
                (s.unchanged, "unchanged"),
            ] {
                ui.label(format!("{n} {name}"));
            }
        });
        ui.horizontal_wrapped(|ui| {
            muted(ui, "0 provider writes · Times shown in local time");
            if let Some(stamp) = &self.compared_at {
                muted(ui, format!("Compared {}", local_stamp(stamp)));
            }
        });
        let changes: Vec<_> = self
            .changes
            .iter()
            .filter(|r| r.change != "unchanged")
            .collect();
        if changes.is_empty() {
            ui.strong(if self.changes.is_empty() {
                "No occurrences in either reading"
            } else {
                "All occurrences have the same time and coverage"
            });
        }
        for (i, change) in changes.into_iter().enumerate() {
            change.render(ui, i == 0, self.simulated_unblock);
        }
        if s.unchanged > 0 {
            ui.checkbox(show_unchanged, format!("Show {} unchanged", s.unchanged));
            if *show_unchanged {
                for change in self.changes.iter().filter(|r| r.change == "unchanged") {
                    change.render(ui, false, self.simulated_unblock);
                }
            }
        }
    }
}

impl Change {
    fn render(&self, ui: &mut Ui, expand: bool, scenario: bool) {
        let fallback = format!(
            "Occurrence {}…",
            self.id.chars().take(8).collect::<String>()
        );
        let title = self
            .title
            .as_deref()
            .filter(|t| !t.is_empty())
            .unwrap_or(&fallback);
        card().show(ui, |ui| {
            egui::CollapsingHeader::new(
                RichText::new(format!("{title} · {}", change_label(&self.change))).strong(),
            )
            .id_salt(("coverage-occurrence", scenario, &self.id))
            .default_open(expand)
            .show(ui, |ui| {
                let after = if scenario {
                    "After · simulated"
                } else {
                    "After · latest reading"
                };
                if ui.available_width() > 520.0 {
                    ui.columns(2, |cols| {
                        reading(
                            &mut cols[0],
                            "Before · saved baseline",
                            self.before.as_ref(),
                        );
                        reading(&mut cols[1], after, self.after.as_ref());
                    });
                } else {
                    reading(ui, "Before · saved baseline", self.before.as_ref());
                    ui.separator();
                    reading(ui, after, self.after.as_ref());
                }
                let changes = &self.destination_changes;
                if (changes.added, changes.removed, changes.changed) != (0, 0, 0) {
                    ui.separator();
                    muted(
                        ui,
                        format!(
                            "Destination entries · {} added · {} removed · {} updated",
                            changes.added, changes.removed, changes.changed
                        ),
                    );
                }
            });
        });
    }
}

#[cfg(test)]
mod tests;
