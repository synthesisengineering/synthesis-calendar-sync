use crate::client::{Job, Worker, words};
use crate::view::{Slot, card, dated_interval, human, local_stamp, muted};
use eframe::egui::{self, Ui};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Block {
    title: Option<String>,
    start: Option<String>,
    end: Option<String>,
    #[serde(default)]
    all_day: bool,
    verification: String,
}

#[derive(Deserialize)]
struct Window {
    start: String,
    end: String,
}

#[derive(Deserialize)]
struct RemovalPlan {
    route_id: String,
    dry_run: bool,
    provider_writes: u64,
    count: usize,
    would_remove: Vec<Block>,
    window: Window,
    pending_work: Option<u64>,
    coverage_complete: bool,
    warning: Option<String>,
}

impl RemovalPlan {
    fn read(route: &str, value: Value) -> Result<Self, String> {
        let plan: Self = serde_json::from_value(value).map_err(|_| "The retirement preview could not be read. Check that the command and desktop are the same version.".to_string())?;
        if plan.route_id != route
            || !plan.dry_run
            || plan.provider_writes != 0
            || plan.count != plan.would_remove.len()
        {
            return Err("The command did not verify a read-only retirement preview for this direction. Refresh the preview.".into());
        }
        Ok(plan)
    }

    fn show(&self, ui: &mut Ui) {
        let singular = self.count == 1;
        ui.strong(if self.coverage_complete {
            "Route retirement preview"
        } else {
            "Partial route retirement preview"
        });
        ui.label(format!(
            "{} Synthesis {} listed for removal · 0 provider writes",
            self.count,
            if singular { "block" } else { "blocks" }
        ));
        muted(
            ui,
            format!(
                "Destination calendar scan · {} to {}",
                local_stamp(&self.window.start),
                local_stamp(&self.window.end)
            ),
        );
        ui.label(match self.pending_work {
            Some(n) => format!(
                "Pending coordination work · {n} {}",
                if n == 1 { "operation" } else { "operations" }
            ),
            None => "Pending coordination work · unavailable".into(),
        });
        if let Some(warning) = &self.warning {
            muted(ui, warning);
        } else if !self.coverage_complete {
            muted(
                ui,
                "Retry the preview when all sources of ownership evidence are available.",
            );
        }
        for block in &self.would_remove {
            ui.separator();
            ui.strong(
                block
                    .title
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Destination title unavailable"),
            );
            match (&block.start, &block.end) {
                (Some(start), Some(end)) if !start.is_empty() && !end.is_empty() => {
                    ui.label(dated_interval(&Slot {
                        start: start.clone(),
                        end: end.clone(),
                        all_day: block.all_day,
                        ..Slot::default()
                    }));
                }
                _ => muted(ui, "Time unavailable"),
            }
            muted(
                ui,
                match block.verification.as_str() {
                    "visible_marker" => {
                        "Visible Synthesis marker on the destination calendar".into()
                    }
                    "saved_receipt" => "Saved Synthesis write receipt".into(),
                    other => format!("Evidence reported by the command · {}", human(other)),
                },
            );
        }
    }
}

#[derive(Default)]
pub struct Retirement {
    generation: u64,
    route: Option<String>,
    result: Option<Result<RemovalPlan, String>>,
    scroll_to_result: bool,
}

impl Retirement {
    pub fn clear(&mut self) {
        self.route = None;
        self.result = None;
        self.scroll_to_result = false;
    }

    pub fn checked(&self) -> Result<bool, String> {
        match &self.result {
            Some(Ok(_)) => Ok(true),
            Some(Err(error)) => Err(error.clone()),
            None => Ok(false),
        }
    }

    pub fn failed(&mut self, error: String) {
        self.clear();
        self.result = Some(Err(error));
    }

    pub fn open_configured(
        &mut self,
        ctx: &egui::Context,
        route: &str,
        configured: &[Value],
        worker: &mut Worker,
    ) {
        if route.is_empty() || !configured.iter().any(|r| r["id"] == route) {
            self.failed(
                "The requested retirement preview needs a route saved in this profile.".into(),
            );
            return;
        }
        self.read(ctx, route, worker);
        self.scroll_to_result = true;
    }

    fn read(&mut self, ctx: &egui::Context, route: &str, worker: &mut Worker) {
        self.generation += 1;
        self.route = Some(route.into());
        self.result = None;
        self.scroll_to_result = false;
        worker.start(
            ctx,
            Job::RetirementPreview(self.generation),
            "Reading route retirement evidence",
            words(&["route", "remove", route, "--dry-run"]),
            None,
        );
    }

    pub fn accept(&mut self, generation: u64, reply: Result<Value, String>) {
        if generation == self.generation
            && let Some(route) = &self.route
        {
            self.result = Some(reply.and_then(|value| RemovalPlan::read(route, value)));
        }
    }

    pub fn control(&mut self, ui: &mut Ui, route: &str, worker: &mut Worker) {
        if route.is_empty() {
            return;
        }
        let current = self.route.as_deref() == Some(route);
        let loading = current && self.result.is_none();
        let label = if current && !loading {
            "Refresh retirement preview"
        } else {
            "Preview route retirement"
        };
        if ui
            .add_enabled(!loading, egui::Button::new(label))
            .on_hover_text("Read which destination blocks Synthesis would remove for this route.")
            .clicked()
        {
            self.read(ui.ctx(), route, worker);
        }
    }

    pub fn details(&mut self, ui: &mut Ui, route: &str) {
        if self.route.as_deref() != Some(route) {
            return;
        }
        let frame = card().show(ui, |ui| {
            match &self.result {
                Some(Ok(plan)) => plan.show(ui),
                Some(Err(message)) => {
                    ui.strong("Retirement preview unavailable");
                    muted(ui, message);
                }
                None => {
                    ui.label("Reading destination blocks and saved receipts…");
                }
            }
            if ui.button("Close retirement preview").clicked() {
                self.clear();
            }
        });
        if self.scroll_to_result && self.result.is_some() {
            self.scroll_to_result = false;
            frame.response.scroll_to_me(Some(egui::Align::Center));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;
    use serde_json::json;

    fn report(route: &str) -> Value {
        json!({
            "route_id":route,"dry_run":true,"provider_writes":0,"count":2,
            "window":{"start":"2027-03-16T00:00:00Z","end":"2027-03-23T00:00:00Z"},
            "pending_work":1,"coverage_complete":true,
            "would_remove":[
                {"key":"invented-a","id":"block-a","start":"2027-03-16","end":"2027-03-17","all_day":true,"title":"Busy","verification":"visible_marker"},
                {"key":"invented-b","id":"block-b","start":null,"end":null,"all_day":false,"title":null,"verification":"saved_receipt"}
            ]
        })
    }

    fn draw(ui: &mut Screen, retirement: &mut Retirement, route: &str, click: Option<&str>) {
        ui.frame(click, |ui, worker| {
            retirement.control(ui, route, worker);
            retirement.details(ui, route);
        });
    }

    #[test]
    fn preview_requires_a_real_route_and_only_requests_a_dry_run() {
        let mut ui = Screen::new();
        let mut retirement = Retirement::default();
        draw(&mut ui, &mut retirement, "", None);
        assert!(!ui.has("Preview route retirement"));
        draw(&mut ui, &mut retirement, "direction", None);
        assert!(ui.has("Preview route retirement") && ui.worker.last_args.is_none());
        draw(
            &mut ui,
            &mut retirement,
            "direction",
            Some("Preview route retirement"),
        );
        assert_eq!(
            ui.worker.last_args.as_ref().unwrap(),
            &words(&["route", "remove", "direction", "--dry-run"])
        );
        retirement.accept(retirement.generation, Ok(report("direction")));
        draw(&mut ui, &mut retirement, "direction", None);
        for text in [
            "2 Synthesis blocks listed for removal · 0 provider writes",
            "Busy",
            "All day",
            "Visible Synthesis marker",
            "Saved Synthesis write receipt",
            "Time unavailable",
            "Pending coordination work · 1 operation",
        ] {
            assert!(
                ui.has(text),
                "Missing accessible retirement evidence {text}"
            );
        }
        assert!(!ui.has("Remove route") && !ui.has("Confirm removal"));
    }

    #[test]
    fn partial_results_explain_missing_coordination_and_ignore_previous_requests() {
        let mut ui = Screen::new();
        let mut retirement = Retirement::default();
        draw(&mut ui, &mut retirement, "A", None);
        draw(
            &mut ui,
            &mut retirement,
            "A",
            Some("Preview route retirement"),
        );
        let earlier = retirement.generation;
        draw(&mut ui, &mut retirement, "B", None);
        draw(
            &mut ui,
            &mut retirement,
            "B",
            Some("Preview route retirement"),
        );
        retirement.accept(earlier, Ok(report("A")));
        assert!(retirement.result.is_none());
        let mut data = report("B");
        data["pending_work"] = Value::Null;
        data["coverage_complete"] = json!(false);
        data["warning"] = json!("Coordination journal is unavailable.");
        retirement.accept(retirement.generation, Ok(data));
        draw(&mut ui, &mut retirement, "B", None);
        assert!(
            ui.has("Partial route retirement preview")
                && ui.has("Pending coordination work · unavailable")
                && ui.has("Coordination journal is unavailable")
        );
        draw(
            &mut ui,
            &mut retirement,
            "B",
            Some("Close retirement preview"),
        );
        retirement.accept(retirement.generation, Ok(report("B")));
        assert!(retirement.route.is_none() && retirement.result.is_none());
    }

    #[test]
    fn a_mismatched_partial_or_mutating_result_is_never_shown_as_a_valid_dry_run() {
        for (field, value) in [
            ("route_id", json!("other")),
            ("dry_run", json!(false)),
            ("provider_writes", json!(1)),
            ("count", json!(3)),
        ] {
            let mut data = report("A");
            data[field] = value;
            assert!(RemovalPlan::read("A", data).is_err());
        }
    }

    #[test]
    fn explicit_desktop_launch_checks_the_configured_direction_before_reading() {
        use crate::client::Options;
        use std::ffi::OsString;
        fn parse(args: &[&str]) -> Result<Options, String> {
            Options::parse(args.iter().map(OsString::from))
        }
        assert!(parse(&["--preview-retirement"]).is_err());
        assert!(
            parse(&[
                "--preview-retirement",
                "example",
                "--view",
                "coverage-example"
            ])
            .is_err()
        );
        let initial = parse(&["--preview-retirement", "direction"]).unwrap();
        let route = initial.retirement_route.as_deref().unwrap();
        let mut retirement = Retirement::default();
        let ctx = egui::Context::default();
        let mut ui = Screen::new();
        retirement.open_configured(&ctx, route, &[json!({"id":"different"})], &mut ui.worker);
        assert!(retirement.checked().is_err() && ui.worker.last_args.is_none());
        retirement.open_configured(&ctx, route, &[json!({"id":"direction"})], &mut ui.worker);
        assert_eq!(
            ui.worker.last_args.unwrap(),
            words(&["route", "remove", "direction", "--dry-run"])
        );
    }
}
