use super::*;
use calendar_sync_core::agenda::{Located, calendar};
use tempfile::tempdir;

const NOTION_HTML: &str = r#"Event blocked with <b><a href="https://www.notion.com/product/calendar?source=blockedEvent">Notion Calendar</a></b>."#;

#[test]
fn notion_marker_distinguishes_generated_blocks_from_ordinary_links() -> Result<()> {
    let (_, originals, _) = review::example()?;
    let mut event = originals[0].clone();
    for note in [
        NOTION_HTML,
        "Event blocked with Notion Calendar.",
        "Details\nEvent blocked with Notion Calendar (https://calendar.notion.com/example)",
        "https://notion.com/product/calendar/?a=b&amp;source=blockedEvent#more",
    ] {
        event.notes = note.into();
        assert!(is_notion_block(&event), "{note}");
    }
    event.title = "Busy".into();
    for note in [
        "",
        "Review Notion Calendar",
        "https://calendar.notion.so/calendar/example",
        "https://www.notion.com/product/calendar",
        "https://www.notion.com/product/calendar#?source=blockedEvent",
        "https://www.notion.com/product/calendar?source=blockedEvents",
        "https://www.notion.com/product/calendar/other?source=blockedEvent",
        "https://www.notion.com.evil.example/product/calendar?source=blockedEvent",
        "https://www.notion.com@example.org/product/calendar?source=blockedEvent",
        "https://example.org/?q=https://www.notion.com/product/calendar?source=blockedEvent",
    ] {
        event.notes = note.into();
        assert!(!is_notion_block(&event), "{note}");
    }
    Ok(())
}

#[test]
fn attributed_copies_are_held_in_both_directions_and_never_adopted() -> Result<()> {
    let temp = tempdir()?;
    let db = Store::open(temp.path())?;
    let (route, originals, _) = review::example()?;
    let original = &originals[..1];
    let mut block = original[0].clone();
    block.notes = NOTION_HTML.into();
    block.ical_uid = None;
    block.open_url = None;
    block.title = "Busy".into();
    let copies: Vec<_> = (0..3)
        .map(|n| {
            let mut copy = block.clone();
            copy.id = format!("other-{n}");
            copy.remote_id = copy.id.clone();
            copy
        })
        .collect();
    for size in 1..=3 {
        let dest = &copies[..size];
        let r = review::report(&db, &route, original, dest, false, None)?;
        let row = &r["rows"][0];
        assert_eq!(
            row["state"],
            if size == 1 {
                "needs_review"
            } else {
                "possible_duplicate"
            }
        );
        let candidates = row["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), size);
        assert!(
            candidates
                .iter()
                .all(|c| c["kind"] == "possible_notion" && c["confirmed"] == false)
        );
        assert!(
            coverage(&db, &route, original, dest)?
                .hold
                .contains(&original[0].id)
        );
        assert_eq!(r["provider_writes"], 0);
    }
    let unmatched = review::report(&db, &route, &[], &copies[..1], false, None)?;
    assert_eq!(
        unmatched["unmatched_destination"][0]["kind"],
        "possible_notion"
    );
    // Reading the other end as a source must not generate an original or a
    // relationship proposal, even after the original destination disappeared.
    for dest in [original, &[]] {
        let r = review::report(&db, &route, &copies, dest, false, None)?;
        assert_eq!(r["summary"]["possible_notion_copy"], 3);
        assert!(
            r["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["candidates"] == json!([]))
        );
        assert_eq!(coverage(&db, &route, &copies, dest)?.hold.len(), 3);
        assert!(db.tracked(&route.id)?.is_empty());
    }
    Ok(())
}

#[test]
fn baseline_reopens_without_storing_titles_or_touching_authority() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(dir.path())?;
    let direction = Direction {
        route: None,
        sample: true,
    };
    let before = export_confirmations(&store)?;
    let saved = baseline::save(&store, &direction, 3, false)?;
    let header = saved["baseline"].clone();
    assert_eq!(header["window"]["timezone"], "UTC");
    assert_eq!(header["window"]["start_date"], "2027-03-16");
    assert_eq!(header["window"]["end_date_exclusive"], "2027-03-19");
    let (route, sources, destinations) = review::example()?;
    let coverage: String =
        store
            .db()
            .query_row("SELECT coverage FROM migration_baselines", [], |row| {
                row.get(0)
            })?;
    // For example the occurrence ID "review" is also part of a legitimate
    // coverage state, "needs_review". Check actual stored strings and keys.
    for event in sources.iter().chain(destinations.iter()) {
        for field in [&event.title, &event.remote_id, &event.notes]
            .into_iter()
            .filter(|s| !s.is_empty())
        {
            assert!(!coverage.contains(&serde_json::to_string(field)?));
        }
    }
    let fields: BTreeMap<String, baseline::Occurrence> = serde_json::from_str(&coverage)?;
    let expected_sources: BTreeSet<_> = sources.iter().map(|e| route.source_ref(&e.id)).collect();
    let expected_blocks: BTreeSet<_> = destinations
        .iter()
        .map(|e| item_key(&route.to, &e.id))
        .collect();
    assert_eq!(
        fields.keys().cloned().collect::<BTreeSet<_>>(),
        expected_sources
    );
    assert!(
        fields
            .values()
            .all(|item| item.blocks.keys().all(|k| expected_blocks.contains(k)))
    );
    assert!(baseline::metadata(&store, &route.id, false)?.is_null());
    assert!(baseline::save(&store, &direction, 5, false).is_err());
    drop(store);
    let store = Store::open(dir.path())?;
    let changed = baseline::compare(&store, &direction, true)?;
    assert_eq!(changed["baseline"], header);
    assert_eq!(changed["summary"]["coverage_changed"], 1);
    assert_eq!(changed["summary"]["unchanged"], 5);
    assert_eq!(
        baseline::compare(&store, &direction, false)?["summary"]["unchanged"],
        6
    );
    let replace = baseline::save(&store, &direction, 4, true)?;
    assert_ne!(
        replace["baseline"]["window"]["end"],
        header["window"]["end"]
    );
    assert_eq!(export_confirmations(&store)?, before);
    assert!(store.tracked(&route.id)?.is_empty());
    Ok(())
}

#[test]
fn replacement_with_identical_coverage_counts_and_title_only_rename_are_distinguishable()
-> Result<()> {
    let (route, mut sources, mut destinations) = review::example()?;
    let analyze = |source: &[_], dest: &[_]| -> Result<_> {
        Ok(review::analyze_in(&route, source, dest, &[], true, &chrono_tz::UTC)?.into_projection())
    };
    let baseline = analyze(&sources, &destinations)?;
    sources[0].title = "Changed private title".into();
    destinations[0].title = "Unavailable".into();
    let renamed = analyze(&sources, &destinations)?;
    assert_eq!(baseline.occurrences, renamed.occurrences);
    destinations[0].id = "replacement-event".into();
    destinations[0].remote_id = "replacement-event".into();
    let after = analyze(&sources, &destinations)?;
    let (changes, summary) = baseline::differences(&baseline.occurrences, &after);
    assert_eq!(summary["coverage_changed"], 1);
    let replaced = changes
        .iter()
        .find(|v| v["change"] == "coverage_changed")
        .unwrap();
    assert_eq!(replaced["before"], replaced["after"]);
    assert_eq!(
        replaced["destination_changes"],
        json!({"added":1,"removed":1,"changed":0})
    );
    assert_eq!(replaced["title"], "Changed private title");
    Ok(())
}

#[test]
fn saved_named_time_zone_preserves_all_day_coverage_across_daylight_saving() -> Result<()> {
    use calendar_sync_providers::Span;
    let zone = chrono_tz::America::New_York;
    let date = NaiveDate::from_ymd_opt(2027, 3, 14).unwrap();
    let window = crate::agenda::date_window_in(date, 1, &zone)?;
    assert_eq!((window.end - window.start).num_hours(), 23);
    let (route, mut sources, mut dest) = review::example()?;
    sources[0].span = Span::AllDay {
        start: date,
        end: date.succ_opt().unwrap(),
    };
    dest[0].span = Span::Timed {
        start: window.start - chrono::Duration::minutes(45),
        end: window.start - chrono::Duration::minutes(15),
    };
    dest[0].notes.clear();
    let count = |zone: &chrono_tz::Tz| -> Result<_> {
        let p = review::analyze_in(&route, &sources[..1], &dest[..1], &[], true, zone)?
            .into_projection();
        Ok(p.occurrences.into_values().next().unwrap().blocks.len())
    };
    assert_eq!(count(&zone)?, 0);
    assert_eq!(count(&chrono_tz::UTC)?, 1);
    Ok(())
}

#[test]
fn observation_defaults_reopens_and_fails_closed() -> Result<()> {
    let directory = tempdir()?;
    let store = Store::open(directory.path())?;
    assert!(observing(&store)?);
    set_observing(&store, false)?;
    drop(store);
    let store = Store::open(directory.path())?;
    assert!(!observing(&store)?);
    store.db().execute(
        "UPDATE settings SET value='unknown' WHERE key='migration_mode'",
        [],
    )?;
    assert!(observing(&store)?);
    Ok(())
}

#[test]
fn rehearsal_has_no_authority_and_missing_identity_or_timing_never_auto_links() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(dir.path())?;
    let before = export_confirmations(&store)?;
    let (route, source, dest) = review::example()?;
    let sample = review::report(&store, &route, &source, &dest, true, None)?;
    let row = sample["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["title"] == "School band instrument fitting")
        .unwrap();
    assert_eq!(row["state"], "possible_duplicate");
    let candidate = row["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "source_link")
        .unwrap();
    assert_eq!(candidate["confirmed"], false);
    let token = candidate["id"].as_str().unwrap();
    assert!(storage::decide(&store, token, false, "linked").is_err());
    let res = storage::decide(&store, token, true, "linked")?;
    assert_eq!(res["provider_writes"], 0);
    assert_eq!(export_confirmations(&store)?, before);
    assert_eq!(status(&store)?["confirmed_count"], 0);
    assert!(store.tracked(&route.id)?.is_empty());
    storage::undo(&store, res["relation"].as_str().unwrap(), true)?;
    Ok(())
}

#[test]
fn foreign_relationship_controls_display_and_coverage_without_ownership() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(dir.path())?;
    let (route, all, copies) = review::example()?;
    let source = &all[..1];
    let dest = &copies[..1];
    let before = export_confirmations(&store)?;
    let report = review::report(&store, &route, source, dest, false, None)?;
    let token = report["rows"][0]["candidates"][0]["id"].as_str().unwrap();
    assert!(
        coverage(&store, &route, source, dest)?
            .hold
            .contains(&source[0].id)
    );
    let relation = storage::decide(&store, token, false, "linked")?;
    assert_ne!(export_confirmations(&store)?, before);
    assert!(is_linked_destination(
        &store,
        &route.to,
        &dest[0].remote_id
    )?);
    let located = vec![
        Located {
            endpoint: route.from.clone(),
            name: "Home".into(),
            writable: true,
            event: source[0].clone(),
        },
        Located {
            endpoint: route.to.clone(),
            name: "Work".into(),
            writable: true,
            event: dest[0].clone(),
        },
    ];
    let shown = group(&store, calendar(&located, &[]))?;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].copies[0].title, "Busy");
    assert_eq!(shown[0].remote_id, source[0].remote_id);
    let only_copy = group(&store, calendar(&located[1..], &[]))?;
    assert!(
        only_copy[0].standalone_copy && !only_copy[0].editable && only_copy[0].open_url.is_none()
    );
    let mut moved = dest.to_vec();
    moved[0].span = all[1].span.clone();
    assert_eq!(
        review::report(&store, &route, source, &moved, false, None)?["rows"][0]["state"],
        "stale"
    );
    assert_eq!(
        review::report(&store, &route, source, &[], false, None)?["rows"][0]["state"],
        "uncovered"
    );
    assert!(coverage(&store, &route, source, &[])?.hold.is_empty());
    assert!(store.tracked(&route.id)?.is_empty());
    assert!(
        storage::decide(&store, token, false, "linked").is_err(),
        "last review invalidates stale candidate"
    );
    storage::undo(&store, relation["relation"].as_str().unwrap(), false)?;
    assert_eq!(export_confirmations(&store)?, before);
    let now = review::report(&store, &route, source, dest, false, None)?;
    storage::decide(
        &store,
        now["rows"][0]["candidates"][0]["id"].as_str().unwrap(),
        false,
        "independent",
    )?;
    assert!(coverage(&store, &route, source, dest)?.hold.is_empty());
    assert_eq!(group(&store, calendar(&located, &[]))?.len(), 2);
    Ok(())
}

#[test]
fn only_explicit_live_review_transfers_between_profiles() -> Result<()> {
    let dir = tempdir()?;
    let first = Store::open(&dir.path().join("first"))?;
    let second = Store::open(&dir.path().join("second"))?;
    let (route, s, d) = review::example()?;
    let live = review::report(&first, &route, &s, &d, false, None)?;
    let token = live["rows"][0]["candidates"][0]["id"].as_str().unwrap();
    storage::decide(&first, token, false, "linked")?;
    let sample = review::report(&first, &route, &s, &d, true, None)?;
    storage::decide(
        &first,
        sample["rows"][0]["candidates"][0]["id"].as_str().unwrap(),
        true,
        "independent",
    )?;
    let exported = export_confirmations(&first)?;
    assert_eq!(exported.as_array().unwrap().len(), 1);
    assert!(!exported.to_string().contains("Busy") && !exported.to_string().contains("google"));
    let tx = second.db().unchecked_transaction()?;
    replace_confirmations(&tx, &exported)?;
    tx.commit()?;
    assert_eq!(
        export_confirmations(&first)?,
        export_confirmations(&second)?
    );
    assert!(observing(&second)? && second.tracked(&route.id)?.is_empty());
    let mut tampered = exported;
    tampered[0]["destination"] = json!("invalid id");
    let tx = second.db().unchecked_transaction()?;
    assert!(replace_confirmations(&tx, &tampered).is_err());
    tx.rollback()?;
    assert_eq!(
        export_confirmations(&first)?,
        export_confirmations(&second)?
    );
    Ok(())
}

#[test]
fn shared_uid_times_and_links_never_guess_between_occurrences() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(dir.path())?;
    let (route, original, mut dest) = review::example()?;
    let mut other = original[0].clone();
    other.id = "separate-invitation".into();
    other.remote_id = other.id.clone();
    let source = [original[0].clone(), other];
    dest.truncate(1);
    let review = review::report(&store, &route, &source, &dest, false, None)?;
    let rows = review["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["state"], "needs_review");
        assert_eq!(row["candidates"][0]["confirmed"], false);
    }
    let first = rows[0]["candidates"][0]["id"].as_str().unwrap();
    let second = rows[1]["candidates"][0]["id"].as_str().unwrap();
    storage::decide(&store, first, false, "linked")?;
    assert!(storage::decide(&store, second, false, "linked").is_err());
    let reverse = Route::new(route.to.clone(), route.from.clone(), Default::default())?;
    assert!(
        coverage(&store, &reverse, &dest, &[])?
            .hold
            .contains(&dest[0].id)
    );
    Ok(())
}
