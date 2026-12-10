use super::*;
use crate::test_ui::Screen;
use serde_json::json;

fn baseline() -> Value {
    json!({"saved_at":"2027-03-16T12:15:00Z","occurrence_count":1,"window":{"start":"2027-03-15T00:00:00Z","end":"2027-03-21T00:00:00Z"}})
}

fn result(scenario: bool) -> Value {
    let side = json!({"state":"needs_review","start":"2027-03-16","end":"2027-03-17","all_day":true,
        "matched_blocks":0,"possible_blocks":1,"independent_events":0});
    json!({"sample":true,"route_id":"invented","provider_writes":0,"baseline":baseline(),
        "simulated_unblock":scenario,"summary":{"unchanged":0,"added":0,"removed":0,"moved":0,"coverage_changed":1},
        "changes":[{"id":"unique","title":"Family appointment","before":side,"after":side,"change":"coverage_changed",
        "destination_changes":{"added":1,"removed":1,"changed":0}}]})
}

impl Screen {
    fn draw(&mut self, coverage: &mut Coverage, route: &str, clicked: Option<&str>) {
        self.frame(clicked, |ui, worker| {
            coverage.ui(ui, route, 5, worker);
        });
    }
}

#[test]
fn header_uses_the_saved_civil_days_and_zone_while_traveling() {
    let mut metadata = baseline();
    metadata["window"] = json!({"start":"2027-03-16T00:00:00Z", "end":"2027-04-15T00:00:00Z",
        "start_date":"2027-03-16", "end_date_exclusive":"2027-04-15", "timezone":"UTC"});
    let mut coverage = Coverage::new(false);
    coverage.reviewed(&metadata);
    coverage.load_saved = false;
    let mut ui = Screen::new();
    ui.draw(&mut coverage, "", None);
    assert!(ui.has("Observation window · Mar 16, 2027 through Apr 14, 2027 · UTC"));

    let travel: Window = serde_json::from_value(json!({"start":"2027-03-15T11:00:00Z", "end":"2027-03-16T11:00:00Z",
        "start_date":"2027-03-16", "end_date_exclusive":"2027-03-17", "timezone":"Pacific/Auckland"})).unwrap();
    assert_eq!(
        travel.label(),
        "Observation window · Mar 16, 2027 · Pacific/Auckland"
    );
    let previous: Window = serde_json::from_value(baseline()["window"].clone()).unwrap();
    assert_eq!(
        previous.label(),
        "Observation window · Mar 15, 2027 at 00:00 +00:00 to Mar 21, 2027 at 00:00 +00:00 (exclusive end)"
    );
}

#[test]
fn accessible_save_recovery_and_replace_require_separate_choices() {
    let mut ui = Screen::new();
    let mut coverage = Coverage::new(false);
    ui.draw(&mut coverage, "real-direction", None);
    assert!(ui.has("Save baseline"));
    assert!(!ui.has("Try a blocker disappearing"));
    ui.draw(&mut coverage, "real-direction", Some("Save baseline"));
    assert_eq!(coverage.pending, Some(Action::Save { replace: false }));
    assert_eq!(
        ui.worker.last_args.as_ref().unwrap(),
        &words(&["migration", "baseline", "real-direction"])
    );
    coverage.accept(
        "real-direction",
        false,
        Err("Provider could not finish reading this calendar".into()),
    );
    ui.worker.pending.clear();
    ui.draw(&mut coverage, "real-direction", None);
    assert!(ui.has("Reload baseline status") && ui.has("could not finish"));
    coverage.reviewed(&baseline());
    coverage.load_saved = false;
    ui.draw(&mut coverage, "real-direction", None);
    ui.draw(&mut coverage, "real-direction", Some("Replace baseline…"));
    assert!(!coverage.busy() && coverage.replace_prompt);
    ui.draw(&mut coverage, "real-direction", Some("Keep saved baseline"));
    assert!(!coverage.replace_prompt && !coverage.busy());
    ui.draw(&mut coverage, "real-direction", Some("Replace baseline…"));
    ui.draw(
        &mut coverage,
        "real-direction",
        Some("Replace saved baseline"),
    );
    assert_eq!(coverage.pending, Some(Action::Save { replace: true }));
    assert_eq!(
        coverage.pending.unwrap().args("real-direction").unwrap(),
        words(&["migration", "baseline", "real-direction", "--replace"])
    );
}

#[test]
fn fictional_view_uses_sample_cli_and_shows_changed_entries_even_with_equal_counts() {
    let mut ui = Screen::new();
    let mut coverage = Coverage::new(false);
    coverage.reviewed(&baseline());
    coverage.load_saved = false;
    ui.draw(&mut coverage, "", None);
    ui.draw(&mut coverage, "", Some("Try a blocker disappearing"));
    let scenario = coverage.pending.unwrap();
    assert_eq!(
        scenario.args("").unwrap(),
        words(&["migration", "compare", "--sample", "--simulate-unblock"])
    );
    assert!(scenario.args("a-real-direction").is_none());
    coverage.accept("invented", true, Ok(result(true)));
    assert!(coverage.checked().unwrap());
    ui.worker.pending.clear();
    ui.draw(&mut coverage, "", None);
    assert!(
        ui.has("Fictional scenario")
            && ui.has("After · simulated")
            && ui.has("Before · saved baseline")
    );
    assert!(ui.has("1 added · 1 removed · 0 updated") && ui.has("Family appointment"));
    assert!(ui.has("Mar 16, 2027 · All day"));
    ui.draw(&mut coverage, "", Some("Compare current coverage"));
    assert_eq!(
        coverage.pending.unwrap().args("").unwrap(),
        words(&["migration", "compare", "--sample"])
    );
    coverage.accept("invented", true, Ok(result(true)));
    assert!(coverage.checked().is_err());
}

#[test]
fn absence_and_exclusive_all_day_end_are_preserved() {
    let mut data = result(false);
    data["changes"][0]["title"] = Value::Null;
    data["changes"][0]["after"] = Value::Null;
    data["changes"][0]["change"] = json!("removed");
    data["changes"][0]["before"]["end"] = json!("2027-03-18");
    data["summary"]["removed"] = json!(1);
    data["summary"]["coverage_changed"] = json!(0);
    let mut coverage = Coverage::new(false);
    coverage.load_saved = false;
    coverage.pending = Some(Action::Compare { scenario: false });
    coverage.accept("invented", true, Ok(data));
    let mut ui = Screen::new();
    ui.draw(&mut coverage, "", None);
    assert!(ui.has("Occurrence left the window") && ui.has("Absent from this reading"));
    assert!(ui.has("Mar 16, 2027 – Mar 17, 2027 · All day"));
    assert!(!ui.has("Family appointment"));
}

#[test]
fn replies_need_current_direction_and_explicit_zero_writes() {
    for (key, invalid) in [
        ("route_id", json!("other")),
        ("sample", json!(false)),
        ("provider_writes", json!(1)),
    ] {
        let mut coverage = Coverage::new(false);
        coverage.pending = Some(Action::Compare { scenario: false });
        let mut data = result(false);
        data[key] = invalid;
        coverage.accept("invented", true, Ok(data));
        assert!(coverage.checked().is_err() && coverage.comparison.is_none());
    }
}

#[test]
fn revisiting_a_direction_only_finishes_its_new_comparison() {
    use crate::migration::Migration;

    let mut migration = Migration::new(crate::client::StartView::Coverage);
    migration.select("first".into());
    let earlier = migration.generation;
    let compare = Some(Action::Compare { scenario: false });
    migration.coverage.pending = compare;
    migration.coverage.replace_prompt = true;
    migration.select("second".into());
    assert!(!migration.coverage.busy() && !migration.coverage.replace_prompt);
    migration.select("first".into());
    let current = migration.generation;
    migration.requested = true;
    migration.accept(
        current,
        Ok(json!({"route_id":"first","baseline":baseline(),"rows":[]})),
    );
    migration.coverage.pending = compare;

    let mut response = result(false);
    response["route_id"] = json!("first");
    response["sample"] = json!(false);
    migration.accept_coverage(earlier, Ok(response.clone()));
    migration.accept_coverage(earlier, Err("Old direction failed".into()));
    assert_eq!(migration.coverage.pending, compare);
    assert!(migration.coverage.error.is_none() && migration.coverage.comparison.is_none());
    assert!(!migration.checked().unwrap());
    migration.accept_coverage(current, Ok(response));
    assert!(migration.checked().unwrap());
    assert!(migration.coverage.comparison.is_some());
}
