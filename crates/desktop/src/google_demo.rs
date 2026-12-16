use crate::view::{self, Slot, muted};
use chrono::DateTime;
use eframe::egui::{self, RichText, Ui};
use serde_json::Value;

#[derive(Clone, PartialEq)]
pub struct GoogleDemo {
    pub active: bool,
    pub audience: String,
    pub view: String,
}

impl Default for GoogleDemo {
    fn default() -> Self {
        Self {
            active: false,
            audience: "unapproved".into(),
            view: "calendar".into(),
        }
    }
}

const AUDIENCES: [(&str, &str); 4] = [
    ("unapproved", "No approval"),
    ("incomplete", "Owner only"),
    ("approved", "Approve both readers"),
    ("withdrawn", "Withdraw approval"),
];
const VIEWS: [(&str, &str); 3] = [
    ("calendar", "Google events"),
    ("titles", "Title reader"),
    ("free-busy", "Free/busy only"),
];

impl GoogleDemo {
    pub fn validate(&mut self, isolated: bool) -> Result<(), String> {
        if (!isolated && *self != Self::default())
            || !AUDIENCES.iter().any(|p| p.0 == self.audience)
            || !VIEWS.iter().any(|p| p.0 == self.view)
        {
            return Err("Choose a valid audience and viewer in the offline Google demo.".into());
        }
        self.active = isolated;
        Ok(())
    }

    pub fn args(&self) -> Vec<String> {
        crate::client::words(&[
            "demo",
            "--google-audience",
            &self.audience,
            "--google-view",
            &self.view,
        ])
    }

    pub fn parse(&self, value: &Value) -> Result<Vec<Slot>, String> {
        let mut slots = view::slots(value)?;
        if !self.active {
            return Ok(slots);
        }
        let restricted = self.audience != "approved" || self.view == "free-busy";
        let invalid = "Could not verify the simulated Google destination.";
        if value["google_view"] != self.view
            || value["google_audience"] != self.audience
            || value["invented"] != true
            || slots.len() != 6
            || value["timezone"] != "America/New_York"
            || slots.iter().enumerate().any(|(i, row)| {
                row.destination != "google/shared-planning"
                    || !row.source.is_empty()
                    || value["rows"][i]["busy"] != true
                    || restricted && row.title != "Busy"
            })
        {
            return Err(invalid.into());
        }
        if self.view == "calendar" {
            let events = value["google_events"]
                .as_array()
                .filter(|v| v.len() == slots.len())
                .ok_or(invalid)?;
            for (slot, resource) in slots.iter_mut().zip(events) {
                let time = |s: &str| DateTime::parse_from_rfc3339(s).map_err(|_| invalid);
                if resource["transparency"] != "opaque"
                    || resource["summary"] != slot.title
                    || time(resource["start"]["dateTime"].as_str().ok_or(invalid)?)?
                        != time(&slot.start)?
                    || time(resource["end"]["dateTime"].as_str().ok_or(invalid)?)?
                        != time(&slot.end)?
                {
                    return Err(invalid.into());
                }
                slot.title = resource["summary"].as_str().ok_or(invalid)?.to_owned();
            }
        } else if value.get("google_events").is_some() {
            return Err(invalid.into());
        }
        Ok(slots)
    }

    pub fn controls(&mut self, ui: &mut Ui) {
        view::title(
            ui,
            "Google Calendar",
            "Tuesday, March 16, 2027 · Eastern time · Six invented events · No account connected",
        );
        ui.add_space(4.);
        view::card().show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            ui.strong("The owner and scheduler can both read event titles.");
            ui.horizontal_wrapped(|ui|{
                for (id,label) in AUDIENCES {
                    ui.selectable_value(&mut self.audience, id.into(), label);
                }
            });
            ui.horizontal_wrapped(|ui|{
                ui.strong("View");
                for (id,label) in VIEWS {
                    ui.selectable_value(&mut self.view, id.into(), label);
                }
            });
            let note=match (self.view.as_str(),self.audience.as_str()){
                ("free-busy",_)=>"Free/busy access hides titles. This viewer cannot see scheduling instructions.",
                (_, "withdrawn")=>"Approval withdrawn. All six event titles are now Busy.",
                (_, "incomplete")=>"The scheduler has not been approved. Shared titles stay Busy for everyone.",
                ("calendar","approved")=>"Both readers approved. These titles were saved on the simulated Google calendar.",
                (_, "approved")=>"Both readers can see the scheduling instructions in their own calendar.",
                _=>"Approve both readers to show scheduling instructions in the shared event titles."
            };
            muted(ui,note);
        });
    }

    pub fn show(&self, ui: &mut Ui, rows: &[Slot]) {
        ui.add_space(8.);
        ui.horizontal_wrapped(|ui| {
            ui.strong(if self.view == "calendar" {
                "Saved Google summaries"
            } else if self.view == "titles" {
                "What the scheduler sees"
            } else {
                "Availability only"
            });
            muted(ui, "All six blocks reserve time");
        });
        let time = |s: &str| {
            DateTime::parse_from_rfc3339(s)
                .map(|t| t.format("%-I:%M %p").to_string())
                .unwrap_or_default()
        };
        view::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    ui.separator();
                }
                ui.horizontal_wrapped(|ui| {
                    ui.add_sized(
                        [184., 27.],
                        egui::Label::new(format!("{} – {}", time(&row.start), time(&row.end))),
                    );
                    let color = if row.title == "Busy" {
                        view::MUTED
                    } else {
                        view::PINE
                    };
                    ui.label(RichText::new(&row.title).strong().color(color));
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;

    #[test]
    fn google_demo_choice_is_explicit_and_stale_rows_do_not_survive_switching() {
        let mut d = GoogleDemo::default();
        d.validate(true).unwrap();
        let mut ui = Screen::new();
        ui.frame(None, |panel, _| d.controls(panel));
        assert_eq!(d.audience, "unapproved");
        ui.frame(Some("Approve both readers"), |panel, _| d.controls(panel));
        assert_eq!(d.audience, "approved");
        ui.frame(Some("Title reader"), |panel, _| d.controls(panel));
        let mut rows = vec![];
        for title in [
            "Family commitment — please ask before booking",
            "Focus time — may book over",
            "Flexible — ask if this time is needed",
            "Busy",
            "Busy",
            "Busy",
        ] {
            rows.push(serde_json::json!({"busy":true,"title":title,"destination":"google/shared-planning"}));
        }
        let mut response = serde_json::json!({"google_audience":"approved","google_view":"titles","invented":true,"timezone":"America/New_York","rows":rows});
        assert!(d.parse(&response).is_ok());
        ui.frame(Some("Free/busy only"), |panel, _| d.controls(panel));
        assert!(ui.has("Free/busy access hides titles"));
        assert!(d.parse(&response).is_err());
        response["google_view"] = serde_json::json!("free-busy");
        assert!(d.parse(&response).is_err());
        ui.frame(Some("Withdraw approval"), |panel, _| d.controls(panel));
        assert_eq!(d.audience, "withdrawn");
        assert!(d.parse(&response).is_err());
    }
}
