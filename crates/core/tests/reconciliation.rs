use anyhow::Result;
use calendar_sync_core::*;
use calendar_sync_providers::{Audience, Event, Receipt, Span, TITLES, Window};
use chrono::{TimeZone, Utc};
use std::collections::{BTreeMap, BTreeSet};

fn instant(hour: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 3, 16, hour, 0, 0).unwrap()
}
fn window() -> Window {
    Window {
        start: instant(0),
        end: instant(23),
    }
}
fn event(id: &str, start: u32) -> Event {
    Event {
        id: id.into(),
        evidence: Default::default(),
        remote_id: id.into(),
        ical_uid: None,
        mobile_link: None,
        open_url: None,
        can_rename: false,
        title: "Original private text".into(),
        notes: "Original private notes".into(),
        span: Span::Timed {
            start: instant(start),
            end: instant(start + 1),
        },
        free: false,
        declined: false,
        mirror_key: None,
        etag: None,
    }
}
fn classify(_: &Event) -> Decision {
    Decision {
        category: Category::Focus,
        status: "Local model".into(),
    }
}
fn route() -> Route {
    let readers = BTreeSet::from(["coordinator".into()]);
    Route::new(
        Endpoint::parse("source/first").unwrap(),
        Endpoint::parse("destination/second").unwrap(),
        Policy {
            guidance: true,
            reason_readers: readers.clone(),
            guidance_readers: readers,
            book_over_focus: true,
        },
    )
    .unwrap()
}
fn observed(c: &Change, id: &str) -> Event {
    Event {
        title: c.mirror.title.clone(),
        span: c.mirror.span.clone(),
        remote_id: id.into(),
        mirror_key: Some(c.mirror.key.clone()),
        etag: Some("revision-1".into()),
        ..event(id, 9)
    }
}
fn audience() -> Audience {
    Audience::Readers(vec!["coordinator".into()])
}

fn proof(c: &Change, id: &str) -> Tracked {
    Tracked {
        mirror: c.mirror.clone(),
        receipt: Receipt {
            id: id.to_owned(),
            etag: "revision-1".into(),
        },
    }
}

#[test]
fn owned_identity_survives_moves_and_restarts_independent_of_overlaps() -> Result<()> {
    let r = route();
    let ts = [event("series/a", 9), event("independent/a", 9)];
    let empty = BTreeMap::new();
    let initial = reconcile(&r, &audience(), &ts, &[], &empty, &window(), classify)?;
    assert_eq!(
        initial.len(),
        1,
        "two originals require only one busy interval"
    );
    assert_ne!(r.mirror_key(&ts[0].id), r.mirror_key(&ts[1].id));
    let dest = [observed(&initial[0], "remote-1")];
    let tracked = BTreeMap::from([(
        initial[0].mirror.key.clone(),
        proof(&initial[0], "remote-1"),
    )]);
    let retry = reconcile(&r, &audience(), &ts, &dest, &tracked, &window(), classify)?;
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].action, Action::Keep);
    let lost = reconcile(&r, &audience(), &ts, &dest, &empty, &window(), classify)?;
    assert!(
        lost.is_empty(),
        "coverage without a receipt cannot authorize an adoption"
    );
    let next = reconcile(
        &r,
        &audience(),
        &[event("series/a", 11)],
        &dest,
        &tracked,
        &window(),
        classify,
    )?;
    assert_eq!(next[0].action, Action::Update);
    assert_eq!(next[0].mirror.key, initial[0].mirror.key);
    let removed = reconcile(&r, &audience(), &[], &dest, &tracked, &window(), classify)?;
    assert_eq!(removed[0].action, Action::Remove);
    assert_eq!(removed[0].previous.as_ref().unwrap().id, "remote-1");
    Ok(())
}
#[test]
fn unrelated_mirrors_declines_free_time_and_confirmed_legacy_holds_are_excluded() -> Result<()> {
    let mut r = route();
    r.excluded.insert(r.source_ref("legacy"));
    let src = [
        Event {
            free: true,
            ..event("free", 8)
        },
        Event {
            declined: true,
            ..event("no", 9)
        },
        Event {
            mirror_key: Some("other-route".into()),
            ..event("clone", 10)
        },
        event("legacy", 11),
        event("real-busy", 12),
    ];
    let dest = [
        Event {
            mirror_key: Some("other-route".into()),
            ..event("unrelated", 11)
        },
        event("actual", 10),
    ];
    let changes = reconcile(
        &r,
        &audience(),
        &src,
        &dest,
        &BTreeMap::new(),
        &window(),
        classify,
    )?;
    assert_eq!(changes.len(), 1);
    assert_eq!(
        changes[0].source_ref.as_deref(),
        Some(r.source_ref("real-busy").as_str())
    );
    Ok(())
}
#[test]
fn destination_guidance_requires_every_title_reader_to_be_approved() {
    let mut policy = route().policy;
    let wider = Audience::Readers(vec!["coordinator".into(), "additional-reader".into()]);
    for (category, title) in [
        (Category::Family, "Ask first — family commitment"),
        (Category::Focus, "May book over — focus time"),
        (Category::Flexible, "Ask if needed — flexible"),
    ] {
        assert_eq!(policy.title(category, &audience()), title);
        for restricted in [Audience::Readers(vec![]), Audience::Unknown, wider.clone()] {
            assert_eq!(policy.title(category, &restricted), "Busy");
        }
    }
    policy.reason_readers.clear();
    assert_eq!(
        policy.title(Category::Family, &audience()),
        "Please ask before booking"
    );
    assert_eq!(policy.title(Category::Focus, &audience()), "May book over");
    assert_eq!(
        policy.title(Category::Flexible, &audience()),
        "Ask if this time is needed"
    );
}

#[test]
fn rewording_guidance_updates_the_owned_block_once() -> Result<()> {
    let r = route();
    let src = [event("focus", 10)];
    let mut old = reconcile(
        &r,
        &audience(),
        &src,
        &[],
        &BTreeMap::new(),
        &window(),
        classify,
    )?
    .remove(0);
    old.mirror.title = "Focus time — may book over".into();
    let run = |block: &Change| {
        let tracked = BTreeMap::from([(block.mirror.key.clone(), proof(block, "owned-focus"))]);
        reconcile(
            &r,
            &audience(),
            &src,
            &[observed(block, "owned-focus")],
            &tracked,
            &window(),
            classify,
        )
    };
    let update = run(&old)?;
    assert_eq!(update.len(), 1);
    assert_eq!(update[0].action, Action::Update);
    assert_eq!(update[0].previous.as_ref().unwrap().id, "owned-focus");
    assert_eq!(update[0].mirror.title, "May book over — focus time");
    let retry = run(&update[0])?;
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].action, Action::Keep);
    Ok(())
}

#[test]
fn private_choice_is_bound_to_one_revision_and_does_not_expand_visibility() -> Result<()> {
    let mut r = route();
    let mut original = event("s", 9);
    original.etag = Some("first".into());
    let reference = r.source_ref(&original.id);
    let version = r.correction_version(&original).unwrap();
    let render = |r: &Route, e: &Event, viewers: &Audience, reason: &str| -> Result<Change> {
        Ok(reconcile(
            r,
            viewers,
            std::slice::from_ref(e),
            &[],
            &BTreeMap::new(),
            &window(),
            |_| Decision::unknown(reason),
        )?
        .remove(0))
    };
    let uncertain = "Uncertain classification";
    r.overrides.insert(reference.clone(), Category::Family);
    let before = r.approval(&audience())?;
    r.approved = Some(before.clone());
    assert_eq!(
        render(&r, &original, &audience(), uncertain)?.mirror.title,
        "Busy"
    );
    assert!(
        r.correct(&reference, Some(Category::Family), Some("bad"))
            .is_err()
    );
    assert_eq!(r.approved.as_deref(), Some(before.as_str()));
    r.correct(&reference, Some(Category::Family), Some(&version))?;
    assert!(r.approved.is_none());
    assert_ne!(r.approval(&audience())?, before);
    let mut r: Route = serde_json::from_slice(&serde_json::to_vec(&r)?)?;
    assert_eq!(
        render(&r, &original, &audience(), uncertain)?.mirror.title,
        "Ask first — family commitment"
    );
    for reason in [
        "Local model unavailable",
        "Possible Notion copy",
        "Busy-only visibility",
    ] {
        assert_eq!(
            render(&r, &original, &audience(), reason)?.mirror.title,
            "Busy"
        );
    }
    for readers in [Audience::Unknown, Audience::Readers(vec!["other".into()])] {
        assert_eq!(
            render(&r, &original, &readers, uncertain)?.mirror.title,
            "Busy"
        );
    }
    for tag in [Some("changed".into()), None] {
        original.etag = tag;
        let stale = render(&r, &original, &audience(), uncertain)?;
        assert_eq!(stale.mirror.title, "Busy");
        assert!(stale.status.contains("changed"));
    }
    r.correct(&reference, None, None)?;
    assert_eq!(r.approval(&audience())?, route().approval(&audience())?);
    Ok(())
}

#[test]
fn audience_and_model_failure_cannot_upgrade_a_title() -> Result<()> {
    let mut r = route();
    let all = [
        Category::Family,
        Category::Focus,
        Category::Flexible,
        Category::Firm,
        Category::Unknown,
    ];
    for c in all {
        assert_eq!(r.policy.title(c, &Audience::Unknown), "Busy");
        assert_eq!(
            r.policy.title(c, &Audience::Readers(vec!["other".into()])),
            "Busy"
        );
        assert!(TITLES.contains(&r.policy.title(c, &audience())));
    }
    r.policy.reason_readers.clear();
    assert_eq!(
        r.policy.title(Category::Family, &audience()),
        "Please ask before booking"
    );
    r.policy.book_over_focus = false;
    assert_eq!(r.policy.title(Category::Focus, &audience()), "Busy");
    r.overrides.insert(r.source_ref("a"), Category::Focus);
    let c = reconcile(
        &r,
        &audience(),
        &[event("a", 8)],
        &[],
        &BTreeMap::new(),
        &window(),
        |_| Decision::unknown("Model unavailable"),
    )?;
    assert_eq!(c[0].mirror.title, "Busy");
    Ok(())
}
#[test]
fn duplicates_fail_closed_and_old_out_of_window_receipts_survive() -> Result<()> {
    let r = route();
    let initial = reconcile(
        &r,
        &audience(),
        &[event("a", 8)],
        &[],
        &BTreeMap::new(),
        &window(),
        classify,
    )?;
    let a = observed(&initial[0], "remote");
    assert!(
        reconcile(
            &r,
            &audience(),
            &[],
            &[a.clone(), a],
            &BTreeMap::new(),
            &window(),
            classify
        )
        .is_err()
    );
    let remembered = Tracked {
        mirror: initial[0].mirror.clone(),
        receipt: Receipt {
            id: "r".into(),
            etag: "e".into(),
        },
    };
    let tracked = BTreeMap::from([(remembered.mirror.key.clone(), remembered)]);
    let later = Window {
        start: instant(18),
        end: instant(23),
    };
    assert!(reconcile(&r, &audience(), &[], &[], &tracked, &later, classify)?.is_empty());
    Ok(())
}
#[test]
fn all_day_dates_and_dst_offsets_preserve_their_semantics() -> Result<()> {
    let r = route();
    let date = chrono::NaiveDate::from_ymd_opt(2027, 3, 13).unwrap();
    let source = [
        Event {
            span: Span::AllDay {
                start: date,
                end: date.succ_opt().unwrap(),
            },
            ..event("all", 12)
        },
        Event {
            span: Span::Timed {
                start: "2027-03-14T01:30:00-05:00".parse()?,
                end: "2027-03-14T03:30:00-04:00".parse()?,
            },
            ..event("dst", 15)
        },
    ];
    let w = Window {
        start: "2027-03-13T00:00:00Z".parse()?,
        end: "2027-03-17T00:00:00Z".parse()?,
    };
    let c = reconcile(
        &r,
        &audience(),
        &source,
        &[],
        &BTreeMap::new(),
        &w,
        classify,
    )?;
    assert_eq!(c[0].mirror.span, source[0].span);
    if let Span::Timed { start, end } = c[1].mirror.span {
        assert_eq!((end - start).num_minutes(), 60);
    } else {
        panic!("expected timed event")
    }
    Ok(())
}

#[test]
fn split_only_gaps_and_preserve_manual_hold_after_loss_of_history() -> Result<()> {
    let r = route();
    let mut middle = event("assistant", 10);
    middle.title = "Hold".into();
    middle.evidence.manual = true;
    middle.span = Span::Timed {
        start: instant(10) + chrono::Duration::minutes(15),
        end: instant(11) - chrono::Duration::minutes(15),
    };
    let original = event("a", 10);
    let plan = |dest: &[Event], tracked: &BTreeMap<String, Tracked>| {
        reconcile(
            &r,
            &Audience::Unknown,
            std::slice::from_ref(&original),
            dest,
            tracked,
            &window(),
            classify,
        )
    };
    let first = plan(std::slice::from_ref(&middle), &BTreeMap::new())?;
    assert_eq!(first.len(), 2);
    let mut dest = vec![middle];
    let mut db = BTreeMap::new();
    for (index, change) in first.iter().enumerate() {
        let w = change.mirror.span.window();
        assert_eq!((w.end - w.start).num_minutes(), 15);
        assert_eq!(change.mirror.key, r.fragment_key("a", index));
        assert!(!change.mirror.key.contains(&r.id));
        assert!(!change.mirror.key.contains(&r.source_ref("a")));
        assert_eq!(change.mirror.mobile_link, None);
        let id = format!("block-{index}");
        dest.push(observed(change, &id));
        db.insert(change.mirror.key.clone(), proof(change, &id));
    }
    assert!(plan(&dest, &db)?.iter().all(|c| c.action == Action::Keep));
    assert!(plan(&dest, &BTreeMap::new())?.is_empty());
    let own = reconcile(&r, &Audience::Unknown, &[], &dest, &db, &window(), classify)?;
    assert_eq!(own.len(), 2);
    assert!(own.iter().all(
        |c| c.action == Action::Remove && c.previous.as_ref().unwrap().id.starts_with("block-")
    ));
    dest[1].evidence.altered = true;
    assert!(plan(&dest, &db).is_err());
    dest[1].mirror_key = None;
    assert!(plan(&dest, &db).is_err());
    Ok(())
}

#[test]
fn manual_holds_and_invites_require_evidence_and_output_never_propagates() -> Result<()> {
    use safety::{Origin, origin};
    let mut e = event("a", 10);
    e.title = "Reserved".into();
    assert_eq!(origin(&e), Origin::Ambiguous);
    e.evidence.invitation = true;
    assert_eq!(origin(&e), Origin::Original);
    e.evidence.invitation = false;
    e.evidence.manual = true;
    assert_eq!(origin(&e), Origin::Original);
    e.notes = "urn:synthesiswork:calendar-sync:v1:lost".into();
    assert_ne!(origin(&e), Origin::Original);
    e.notes.clear();
    e.ical_uid = Some("opaque@agenda.invalid".into());
    assert_eq!(origin(&e), Origin::Output);
    assert!(!safety::occupied(&e));
    e.ical_uid = None;
    e.mirror_key = Some("damaged".into());
    let changes = reconcile(
        &route(),
        &audience(),
        &[e],
        &[],
        &BTreeMap::new(),
        &window(),
        |_| panic!("A suspected mirror reached the model"),
    )?;
    assert!(changes.is_empty());
    Ok(())
}

#[test]
fn protected_reference_is_destination_bound_and_restorable() -> Result<()> {
    let a = route();
    let mut b = a.clone();
    b.to.calendar = "other".into();
    let key = a.mirror_key("example");
    assert_ne!(key, b.mirror_key("example"));
    assert_ne!(key, route().mirror_key("example"));
    let mut record = serde_json::to_value(&a)?;
    let saved: Route = serde_json::from_value(record.clone())?;
    assert_eq!(saved.mirror_key("example"), key);
    record.as_object_mut().unwrap().remove("marker_seed");
    let lost: Route = serde_json::from_value(record)?;
    assert!(!lost.protected());
    assert!(
        reconcile(
            &lost,
            &audience(),
            &[event("example", 10)],
            &[],
            &BTreeMap::new(),
            &window(),
            classify
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn cancellation_cannot_erase_the_surviving_contributors_busy_time() -> Result<()> {
    let r = route();
    let occurrence = event("first", 10);
    let survivor = event("second", 10);
    let initial = reconcile(
        &r,
        &Audience::Unknown,
        &[occurrence, survivor.clone()],
        &[],
        &BTreeMap::new(),
        &window(),
        classify,
    )?;
    assert_eq!(initial.len(), 1);
    let dest = [observed(&initial[0], "group")];
    let tracked = BTreeMap::from([(initial[0].mirror.key.clone(), proof(&initial[0], "group"))]);
    let next = reconcile(
        &r,
        &Audience::Unknown,
        &[survivor],
        &dest,
        &tracked,
        &window(),
        classify,
    )?;
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].action, Action::Keep);
    assert_eq!(next[0].mirror, initial[0].mirror);
    Ok(())
}
