use super::*;
#[test]
fn wider_readers_require_review_even_if_sharing_later_returns_to_the_old_list() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path())?;
    let mut original = route()?;
    original.policy.guidance = true;
    original.enabled = true;
    original.approved =
        Some(original.approval(&Audience::Readers(vec!["desk@example.test".into()]))?);
    store.save_route(&original)?;
    let mut effective = original.clone();
    suspend_rich_titles(&store, &mut effective)?;
    let next = store.route(&original.id)?;
    assert!(next.enabled && next.policy.guidance);
    assert!(next.approved.is_none());
    assert!(!effective.policy.guidance);
    Ok(())
}
use calendar_sync_core::{Category, Endpoint};
use calendar_sync_providers::ProviderKind;
use std::cell::Cell;
fn route() -> Result<Route> {
    Route::new(
        Endpoint::parse("home/main")?,
        Endpoint::parse("office/work")?,
        Policy::default(),
    )
}

#[test]
fn busy_only_readers_skip_model_discovery_even_with_private_titles() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path())?;
    let mut route = route()?;
    route.policy.guidance = true;
    route
        .policy
        .guidance_readers
        .insert("desk@example.invalid".into());
    let events: Vec<_> = calendar_sync_core::sample::source_events("normal")
        .into_iter()
        .map(|(_, e, _)| e)
        .collect();
    let mut model = None;
    for audience in [
        Audience::Unknown,
        Audience::Readers(vec!["other@example.invalid".into()]),
    ] {
        let changes = projection(
            &store,
            &route,
            &audience,
            &events,
            &[],
            &window(),
            &mut model,
        )?;
        assert_eq!(changes.len(), events.len());
        assert!(changes.iter().all(|c| c.mirror.title == "Busy"));
        assert!(model.is_none());
    }
    assert!(
        route
            .policy
            .uses_classification(&Audience::Readers(vec!["desk@example.invalid".into()]))
    );
    Ok(())
}
#[test]
fn private_proposal_never_enters_viewer_projection_or_provider_data() -> Result<()> {
    let route = route()?;
    let (_, mut original, _) = calendar_sync_core::sample::source_events("normal")
        .into_iter()
        .next()
        .unwrap();
    original.title = "Family visit with a cousin".into();
    original.notes = "Echo a private topic".into();
    original.etag = Some("invented-revision".into());
    let source = [original];
    let changes = reconcile(
        &route,
        &Audience::Unknown,
        &source,
        &[],
        &BTreeMap::new(),
        &window(),
        |_| Decision::unknown("Uncertain classification"),
    )?;
    assert_eq!(changes.len(), 1);
    let prior = serde_json::to_value(&changes[0].mirror)?;
    let rows =
        owner_suggestion::owner_rows(&route, &changes, &source, Some(&mut Model::discover()?));
    assert_eq!(rows[0].title, "Busy");
    assert!(rows[0].status.contains("Family commitment"));
    assert_eq!(
        rows[0].correction_version,
        route.correction_version(&source[0])
    );
    assert!(!serde_json::to_string(&rows)?.contains("cousin"));
    assert!(!serde_json::to_string(&rows)?.contains("invented-revision"));
    for viewer in [Viewer::Availability, Viewer::Titles] {
        let text = viewer_projection(&changes, viewer).to_string();
        assert!(text.contains("Busy"));
        for excluded in [
            "Family",
            "cousin",
            "private topic",
            "suggestion",
            "revision",
            "source_ref",
        ] {
            assert!(!text.contains(excluded));
        }
    }
    assert_eq!(prior, serde_json::to_value(&changes[0].mirror)?);
    assert_eq!(
        owner_suggestion::owner_rows(&route, &changes, &source, None)[0].status,
        "Uncertain classification"
    );
    Ok(())
}
#[test]
fn contextual_suggestion_requires_a_current_approved_correction() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path())?;
    let mut route = route()?;
    route.policy.guidance = true;
    route.policy.book_over_focus = true;
    route
        .policy
        .guidance_readers
        .insert("desk@example.invalid".into());
    let audience = Audience::Readers(vec!["desk@example.invalid".into()]);
    let mut events = [calendar_sync_core::sample::source_events("normal")
        .remove(0)
        .1];
    events[0].title = "Focus time for astronomy".into();
    events[0].etag = Some("revision-one".into());
    let mut model = None;
    let plan = |r: &Route, e: &[Event], m: &mut Option<Model>| {
        projection(&store, r, &audience, e, &[], &window(), m)
    };
    let proposals = plan(&route, &events, &mut model)?;
    assert_eq!(proposals[0].mirror.title, "Busy");
    let rows = owner_suggestion::owner_rows(&route, &proposals, &events, model.as_mut());
    assert!(rows[0].status.contains("Focus time"));
    assert!(
        !viewer_projection(&proposals, Viewer::Titles)
            .to_string()
            .contains("Focus")
    );
    route.correct(
        rows[0].source_ref.as_ref().unwrap(),
        Some(Category::Focus),
        rows[0].correction_version.as_deref(),
    )?;
    assert!(route.approved.is_none());
    route.approved = Some(route.approval(&audience)?);
    assert_eq!(
        plan(&route, &events, &mut model)?[0].mirror.title,
        "May book over"
    );
    events[0].etag = Some("revision-two".into());
    assert_eq!(plan(&route, &events, &mut model)?[0].mirror.title, "Busy");
    Ok(())
}
struct Interrupted {
    calls: Cell<usize>,
    guard: Option<Rc<dyn Fn() -> Result<()>>>,
}
impl Writer for Interrupted {
    fn guard(&mut self, g: Rc<dyn Fn() -> Result<()>>) {
        self.guard = Some(g);
    }
    fn lookup(&self, _: &str, _: &str, _: Option<&Receipt>) -> Result<Option<Event>> {
        Ok(None)
    }
    fn redact(&self, _: &str, _: &str, _: &Receipt) -> Result<Option<Receipt>> {
        unreachable!()
    }
    fn write(&self, _: &str, m: &Mirror, _: Option<&Receipt>) -> Result<Receipt> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        ensure!(n != 1, "Simulated failure before the provider send");
        self.guard.as_ref().unwrap()()?;
        Ok(Receipt {
            id: m.key.clone(),
            etag: format!("revision-{n}"),
        })
    }
    fn delete(&self, _: &str, _: &str, _: &Receipt) -> Result<()> {
        Ok(())
    }
}
#[test]
fn restored_receipt_requires_the_current_original_after_handoff() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path())?;
    let route = route()?;
    db.save_route(&route)?;
    let key = route.fragment_key("occurrence", 0);
    let mut receipt = Tracked {
        mirror: Mirror {
            key: key.clone(),
            span: calendar_sync_core::sample::source_events("normal")[0]
                .1
                .span
                .clone(),
            title: "Busy".into(),
            mobile_link: None,
        },
        receipt: Receipt {
            id: "destination".into(),
            etag: "original".into(),
        },
    };
    let missing = |now| db.missing_origin(&route.id, &key, now);
    db.import_receipt(&route.id, &receipt, Some("before"))?;
    assert_eq!(missing(0)?, None);
    // An ID can change even without an edit to an existing destination.
    db.import_receipt(&route.id, &receipt, Some("after"))?;
    assert_eq!(missing(90)?, None);
    db.import_receipt(&route.id, &receipt, Some("after"))?;
    assert_eq!(missing(149)?, None);
    assert_eq!(missing(150)?.as_deref(), Some("after"));
    receipt.receipt.etag = "new".into();
    db.import_receipt(&route.id, &receipt, Some("after"))?;
    assert_eq!(missing(151)?, None);
    assert_eq!(missing(211)?.as_deref(), Some("after"));
    // A missing or invalid source must never reuse stale cancellation proof.
    assert!(
        db.import_receipt(&route.id, &receipt, Some("bad\nref"))
            .is_err()
    );
    assert_eq!(db.source_remote(&route.id, &key)?.as_deref(), Some("after"));
    db.import_receipt(&route.id, &receipt, None)?;
    assert_eq!(missing(300)?, None);
    assert_eq!(missing(500)?, None);
    Ok(())
}

#[test]
fn retry_after_partial_writes_keeps_saved_identity() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path())?;
    let route = route()?;
    store.save_route(&route)?;
    let source: Vec<_> = calendar_sync_core::sample::source_events("normal")
        .into_iter()
        .take(2)
        .map(|(_, e, _)| e)
        .collect();
    let w = Window {
        start: "2027-03-16T00:00:00Z".parse()?,
        end: "2027-03-17T00:00:00Z".parse()?,
    };
    let classify = |_: &Event| Decision::unknown("Local model unavailable");
    let work = reconcile(
        &route,
        &Audience::Unknown,
        &source,
        &[],
        &BTreeMap::new(),
        &w,
        classify,
    )?;
    let authority = tempfile::tempdir()?;
    let lease = coordination::testing_lease(authority.path())?;
    let mut writer = Interrupted {
        calls: Cell::new(0),
        guard: None,
    };
    assert!(apply(&store, &route, &mut writer, &work, &lease, &BTreeMap::new()).is_err());
    let mut tracked = store.tracked(&route.id)?;
    assert_eq!(tracked.len(), 1);
    let saved = tracked.remove(&work[0].mirror.key).unwrap();
    let mut on_server = source[0].clone();
    on_server.id = saved.receipt.id.clone();
    on_server.remote_id = saved.receipt.id;
    on_server.mirror_key = Some(saved.mirror.key);
    on_server.mobile_link = saved.mirror.mobile_link;
    on_server.title = "Busy".into();
    on_server.etag = Some(saved.receipt.etag);
    drop(store);
    let reopened = Store::open(temp.path())?;
    let next = reconcile(
        &route,
        &Audience::Unknown,
        &source,
        &[on_server],
        &reopened.tracked(&route.id)?,
        &w,
        classify,
    )?;
    assert_eq!(next[0].action, Action::Keep);
    assert_eq!(next[1].action, Action::Create);
    let recovered = recover(&reopened, &route, &writer, &lease)?;
    assert!(recovered.unresolved.is_empty());
    apply(
        &reopened,
        &route,
        &mut writer,
        &next,
        &lease,
        &recovered.confirmed,
    )?;
    assert_eq!(reopened.tracked(&route.id)?.len(), 2);
    Ok(())
}
#[test]
fn approval_binds_route_and_audience_once_and_vaults_are_separate() -> Result<()> {
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let s = Store::open(first.path())?;
    let mut r = route()?;
    s.save_route(&r)?;
    let audience = Audience::Readers(vec!["desk@example.test".into()]);
    let digest = r.approval(&audience)?;
    let token = s.preview_receipt(&r.id, &digest)?;
    let changed = r.approval(&Audience::Unknown)?;
    assert!(s.consume_approval(&mut r, &token, &changed).is_err());
    s.consume_approval(&mut r, &token, &digest)?;
    assert!(r.enabled);
    assert!(s.consume_approval(&mut r, &token, &digest).is_err());
    let a = calendar_sync_providers::Account {
        id: "office".into(),
        provider: ProviderKind::Outlook,
    };
    assert_ne!(s.vault(&a)?.id, Store::open(second.path())?.vault(&a)?.id);
    let key = "illustrative-fingerprint";
    let original = Decision {
        category: Category::Focus,
        status: "Local model".into(),
    };
    s.cache(key, &original)?;
    assert_eq!(s.decision(key)?.unwrap().category, Category::Focus);
    let held = s.lock()?;
    assert!(Store::open(first.path())?.lock().is_err());
    drop(held);
    Ok(())
}
#[test]
fn returning_notion_block_cannot_trigger_a_write_or_model_call() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path())?;
    let mut r = route()?;
    let mut copy = calendar_sync_core::sample::source_events("normal")
        .remove(0)
        .1;
    copy.notes = "Event blocked with Notion Calendar.".into();
    let key = format!("scs1-{}-{}", r.id, r.source_ref(&copy.id));
    let own = Event {
        id: "prior".into(),
        remote_id: "prior".into(),
        mirror_key: Some(key),
        etag: Some("v1".into()),
        ..copy.clone()
    };
    let source = [copy];
    let audience = Audience::Readers(vec!["desk@example.invalid".into()]);
    r.policy
        .guidance_readers
        .insert("desk@example.invalid".into());
    for rich in [false, true] {
        r.policy.guidance = rich;
        for dest in [&[][..], std::slice::from_ref(&own)] {
            let mut model = None;
            let mut changes = projection(&db, &r, &audience, &source, dest, &window(), &mut model)?;
            assert!(model.is_none());
            assert_eq!(migration_holds(&db, &r, &source, dest, &mut changes)?, 1);
            assert!(changes.is_empty());
        }
    }
    assert!(existing_blocks(&r, &source, &source).is_empty());
    Ok(())
}

#[test]
fn migration_preview_names_unowned_intervals_without_exposing_subjects() -> Result<()> {
    let r = route()?;
    let src = calendar_sync_core::sample::source_events("normal")
        .remove(0)
        .1;
    let dest = Event {
        title: "private title from an independent calendar".into(),
        ..src.clone()
    };
    let rows = existing_blocks(&r, &[src], &[dest.clone(), dest]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["candidate_count"], 2);
    assert!(!rows[0].to_string().contains("private title"));
    Ok(())
}

#[test]
fn fresh_foreign_copy_triggers_coexistence_and_absence_requires_two_scans() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path())?;
    let r = route()?;
    db.save_route(&r)?;
    let mut e = calendar_sync_core::sample::source_events("normal")
        .remove(0)
        .1;
    e.notes = "Event blocked with Notion Calendar.".into();
    let events = std::slice::from_ref(&e);
    assert!(foreign_writer(&db, &r, events, &[], false)?);
    assert!(!foreign_writer(&db, &r, events, &[], true)?);
    e.etag = Some("new".into());
    assert!(foreign_writer(&db, &r, &[e], &[], false)?);
    db.note_origin(&r.id, "mirror", "previous")?;
    assert!(db.missing_origin(&r.id, "mirror", 100)?.is_none());
    assert!(db.missing_origin(&r.id, "mirror", 159)?.is_none());
    assert_eq!(
        db.missing_origin(&r.id, "mirror", 160)?.as_deref(),
        Some("previous")
    );
    db.note_origin(&r.id, "mirror", "returned")?;
    assert!(db.missing_origin(&r.id, "mirror", 300)?.is_none());
    Ok(())
}

#[test]
fn batch_guard_checks_the_entire_unattended_plan_before_writes() -> Result<()> {
    let r = route()?;
    let e = calendar_sync_core::sample::source_events("normal")
        .remove(0)
        .1;
    let c = reconcile(
        &r,
        &Audience::Unknown,
        &[e],
        &[],
        &BTreeMap::new(),
        &window(),
        |_| Decision::unknown("busy"),
    )?
    .remove(0);
    let usage = json!({"total":0,"retirements":0,"destinations":{}});
    check_allowance(&r, &vec![c.clone(); 5], &usage)?;
    assert!(check_allowance(&r, &vec![c.clone(); 6], &usage).is_err());
    let mut pair = usage.clone();
    pair["total"] = json!(12);
    assert!(check_allowance(&r, std::slice::from_ref(&c), &pair).is_err());
    let mut retirement = c;
    retirement.action = Action::Remove;
    assert!(check_allowance(&r, &vec![retirement; 3], &usage).is_err());
    Ok(())
}
