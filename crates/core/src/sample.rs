//! An offline, invented first-run walkthrough. Live routes always use local inference.
use crate::{Category, Decision, Endpoint, Policy, Route, model::Model, reconcile, rows};
use anyhow::{Result, ensure};
use calendar_sync_providers::{Audience, Event, SimulatedGoogleCalendar, Span, Window};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const GOOGLE: &str = "google/shared-planning";

pub fn demo(scenario: &str, fresh: bool) -> Result<Value> {
    project(
        scenario,
        fresh,
        "unknown",
        &mut SimulatedGoogleCalendar::default(),
    )
}

/// A fresh in-memory calendar for each invocation. Withdrawal exercises an update
/// of the six approved events before exposing any view of the revoked state.
pub fn google_demo(audience: &str, view: &str) -> Result<Value> {
    ensure!(
        matches!(
            audience,
            "unapproved" | "incomplete" | "approved" | "withdrawn"
        ),
        "Unknown demo audience"
    );
    ensure!(
        matches!(view, "calendar" | "titles" | "free-busy"),
        "Unknown Google demo view"
    );
    let mut google = SimulatedGoogleCalendar::default();
    if audience == "withdrawn" {
        project("normal", false, "approved", &mut google)?;
    }
    project("normal", false, audience, &mut google)?;
    let mut rows = Vec::new();
    for block in google.read(view != "free-busy")? {
        let (start, end, day) = crate::bounds(&block.span);
        ensure!(
            !block.free && !day && block.notes.is_empty(),
            "Invalid simulated Google block"
        );
        rows.push(
            json!({"start":start,"end":end,"busy":true,"title":block.title,"destination":GOOGLE}),
        );
    }
    rows.sort_by(|a, b| a["start"].as_str().cmp(&b["start"].as_str()));
    ensure!(rows.len() == 6, "Expected the six invented Google blocks");
    let mut data = json!({"invented":true,"classification":"Google Calendar simulation",
        "google_view":view,"google_audience":audience,"rows":rows});
    if view == "calendar" {
        let mut events: Vec<_> = google.stored().map(|raw| json!({
            "id":raw["id"], "summary":raw["summary"], "start":raw["start"],
            "end":raw["end"], "transparency":raw["transparency"], "visibility":raw["visibility"]
        })).collect();
        events.sort_by(|a, b| {
            a["start"]["dateTime"]
                .as_str()
                .cmp(&b["start"]["dateTime"].as_str())
        });
        data["google_events"] = Value::Array(events);
    }
    Ok(data)
}

fn project(
    scenario: &str,
    fresh: bool,
    approval: &str,
    google: &mut SimulatedGoogleCalendar,
) -> Result<Value> {
    ensure!(
        ["normal", "outage", "wider", "move", "override"].contains(&scenario),
        "Choose normal, outage, wider, move or override"
    );
    let time = |h, m| Utc.with_ymd_and_hms(2027, 3, 16, h, m, 0).unwrap();
    let readers = BTreeSet::from(["assistant".to_owned()]);
    let policy = Policy {
        guidance: true,
        reason_readers: readers.clone(),
        guidance_readers: readers.clone(),
        book_over_focus: true,
    };
    let mut model = if fresh {
        Some(Model::discover()?)
    } else {
        None
    };
    let window = Window {
        start: time(0, 0),
        end: time(23, 59),
    };
    let mut all = Vec::new();
    for (source, event, category) in source_events(scenario) {
        let id = event.id.as_str();
        let decision = if scenario == "outage" {
            Decision::unknown("Local model unavailable")
        } else if let Some(model) = model.as_mut() {
            model.classify(&event)
        } else {
            Decision {
                category,
                status: if category == Category::Unknown {
                    "Uncertain sample"
                } else {
                    "Illustrative sample"
                }
                .into(),
            }
        };
        for destination in [
            "outlook/scheduling-desk",
            GOOGLE,
            "icloud/home-availability",
        ] {
            let mut route = Route::new(
                Endpoint::parse(source)?,
                Endpoint::parse(destination)?,
                policy.clone(),
            )?;
            // The two simulated passes must refer to the same invented installation.
            route.marker_seed = Some(crate::safety::MarkerSeed::sample());
            let audience = if destination.starts_with("outlook/") && scenario != "wider" {
                Audience::Readers(vec!["assistant".into()])
            } else if destination == GOOGLE && scenario != "wider" && approval != "unknown" {
                // Both named readers can see a shared summary. The separate
                // availability-only viewer never receives event details.
                let readers = vec!["owner".to_string(), "scheduler".to_string()];
                let approved = match approval {
                    "approved" => readers.iter().cloned().collect(),
                    "incomplete" => BTreeSet::from([readers[0].clone()]),
                    _ => BTreeSet::new(),
                };
                route.policy.reason_readers = approved.clone();
                route.policy.guidance_readers = approved;
                Audience::Readers(readers)
            } else {
                Audience::Unknown
            };
            if id == "maps" && scenario != "override" {
                route.overrides.insert(route.source_ref(id), Category::Firm);
            }
            let changes = reconcile(
                &route,
                &audience,
                std::slice::from_ref(&event),
                &[],
                &BTreeMap::new(),
                &window,
                |_| decision.clone(),
            )?;
            if destination == GOOGLE {
                for item in &changes {
                    google.put(&item.mirror)?;
                }
            }
            all.extend(rows(&route, &changes));
        }
    }
    all.sort_by(|a, b| (&a.start, &a.destination).cmp(&(&b.start, &b.destination)));
    Ok(
        json!({"scenario":scenario,"invented":true,"classification":if fresh {"local inference"} else {"illustrative sample"},
            "model":model.and_then(|m|m.name),"rows":all,"timezone":"UTC"}),
    )
}

pub fn source_events(scenario: &str) -> Vec<(&'static str, Event, Category)> {
    let time = |h, m| Utc.with_ymd_and_hms(2027, 3, 16, h, m, 0).unwrap();
    let mut examples = vec![
        (
            "icloud/home",
            "band-fitting",
            "School band instrument fitting",
            "Take my child to an appointment to fit a school band instrument.",
            Category::Family,
            13,
            0,
            13,
            45,
        ),
        (
            "google/studio",
            "write",
            "Write the coast trail handbook",
            "A solo heads-down writing block; there are no attendees.",
            Category::Focus,
            14,
            0,
            15,
            30,
        ),
        (
            "icloud/home",
            "pickup",
            "Collect the exhibition signs",
            "A movable pickup window; I can rearrange it if someone needs the time. Ask first.",
            Category::Flexible,
            16,
            30,
            17,
            0,
        ),
        (
            "outlook/work",
            "review",
            "Approve the specimen catalogue",
            "A fixed review meeting with the publisher.",
            Category::Firm,
            17,
            30,
            18,
            0,
        ),
        (
            "google/studio",
            "maps",
            "Draw the gallery floor plan",
            "Solitary focus time for drawing.",
            Category::Focus,
            17,
            45,
            18,
            15,
        ),
        (
            "icloud/home",
            "hold",
            "Hold",
            "",
            Category::Unknown,
            19,
            0,
            19,
            30,
        ),
    ];
    if scenario == "move" {
        let family = &mut examples[0];
        family.5 = 15;
        family.6 = 45;
        family.7 = 16;
        family.8 = 30;
    }
    examples
        .into_iter()
        .map(|(source, id, subject, notes, category, sh, sm, eh, em)| {
            let event = Event {
                evidence: calendar_sync_providers::Evidence {
                    manual: id == "hold",
                    ..Default::default()
                },
                id: id.into(),
                remote_id: id.into(),
                ical_uid: None,
                mobile_link: None,
                open_url: None,
                can_rename: false,
                title: subject.into(),
                notes: notes.into(),
                span: Span::Timed {
                    start: time(sh, sm),
                    end: time(eh, em),
                },
                free: false,
                declined: false,
                mirror_key: None,
                etag: None,
            };
            (source, event, category)
        })
        .collect()
}
