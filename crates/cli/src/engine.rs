#[path = "owner_suggestion.rs"]
mod owner_suggestion;
#[cfg(test)]
#[path = "review/worker_tests.rs"]
mod review_verification;
#[cfg(test)]
#[path = "engine_tests.rs"]
mod verification;

use crate::{
    Viewer,
    coordination::{self, Intent, Kind, Lease},
    migration, route_value,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{
    Action, Change, Decision, Policy, Route, Tracked, fingerprint,
    model::Model,
    reconcile, rows,
    safety::{self, Origin, occupied, origin},
};
use calendar_sync_providers::{Audience, Event, Mirror, Provider, Receipt, Window};
use chrono::{Days, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

fn window() -> Window {
    let today = Utc::now().date_naive();
    Window {
        start: (today - Days::new(30))
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc(),
        end: (today + Days::new(366))
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc(),
    }
}
fn destination(store: &Store, route: &Route, write: bool) -> Result<(Provider, Audience)> {
    let api = Provider::open(&store.provider_account(&route.to.account)?)?;
    let cal = api
        .calendars()?
        .into_iter()
        .find(|c| c.id == route.to.calendar)
        .context("Destination calendar is no longer visible")?;
    ensure!(!write || cal.writable, "Destination calendar is read-only");
    Ok((api, cal.audience))
}
struct SourceSnapshots {
    window: Window,
    read: BTreeMap<String, Rc<Vec<Event>>>,
}
impl SourceSnapshots {
    fn new() -> Self {
        Self {
            window: window(),
            read: BTreeMap::new(),
        }
    }
    fn source(&mut self, store: &Store, route: &Route) -> Result<Rc<Vec<Event>>> {
        let endpoint = route.from.label();
        if let Some(existing) = self.read.get(&endpoint) {
            return Ok(Rc::clone(existing));
        }
        // Every destination of a source sees the same completed snapshot during this pass.
        // A failed page never becomes a cached empty calendar.
        let mut rows = Provider::open(&store.provider_account(&route.from.account)?)?
            .events(&route.from.calendar, &self.window)?;
        crate::review::annotate(store, &route.from, &mut rows)?;
        let events = Rc::new(rows);
        self.read.insert(endpoint, Rc::clone(&events));
        Ok(events)
    }
}
fn projection(
    store: &Store,
    route: &Route,
    audience: &Audience,
    source: &[Event],
    dest: &[Event],
    w: &Window,
    model: &mut Option<Model>,
) -> Result<Vec<Change>> {
    let tracked = store.tracked(&route.id)?;
    let linked = migration::linked_outputs(store, route, source)?;
    let sanitized;
    let source = if linked.is_empty() {
        source
    } else {
        sanitized = source
            .iter()
            .cloned()
            .map(|mut e| {
                if linked.contains(&e.id) {
                    e.mirror_key = Some("reviewed-copy".into());
                }
                e
            })
            .collect::<Vec<_>>();
        &sanitized
    };
    if !route.policy.uses_classification(audience) {
        if !tracked.is_empty() && route.enabled && crate::review::available(store)? {
            let managed = crate::review::managed::inspect(
                store,
                route,
                source,
                dest,
                w,
                route.approved.as_deref() == Some(&route.approval(audience)?),
                Utc::now(),
                |t| crate::review::managed::absence(store, route, t),
            )?;
            let mut changes =
                managed
                    .holds
                    .reconcile(route, audience, source, dest, &tracked, w, |_| {
                        Decision::unknown("Busy-only visibility")
                    })?;
            changes.extend(managed.retire);
            return Ok(changes);
        }
        return reconcile(route, audience, source, dest, &tracked, w, |_| {
            Decision::unknown("Busy-only visibility")
        });
    }
    let mut decisions = BTreeMap::new();
    for event in source.iter().filter(|e| {
        !e.free
            && !e.declined
            && origin(e) == Origin::Original
            && !route.excluded.contains(&route.source_ref(&e.id))
    }) {
        // Preserve the key until migration_holds filters all actions, including
        // retirement of an already tracked block. Never infer a title for a copy.
        if migration::is_notion_block(event) {
            decisions.insert(event.id.as_str(), Decision::unknown("Possible Notion copy"));
            continue;
        }
        let model = match &mut *model {
            Some(existing) => existing,
            slot @ None => slot.insert(Model::discover()?),
        };
        let key = model.persistent_key(event);
        let cached = match &key {
            Some(key) => store.decision(key)?,
            None => None,
        };
        let d = match cached {
            Some(v) => v,
            None => {
                let value = model.for_projection(event);
                if let Some(key) = key
                    && matches!(
                        value.status.as_str(),
                        "Local model" | "Uncertain classification"
                    )
                {
                    store.cache(&key, &value)?;
                }
                value
            }
        };
        decisions.insert(event.id.as_str(), d);
    }
    reconcile(route, audience, source, dest, &tracked, w, |event| {
        decisions[event.id.as_str()].clone()
    })
}
fn migration_holds(
    store: &Store,
    route: &Route,
    source: &[Event],
    dest: &[Event],
    changes: &mut Vec<Change>,
) -> Result<usize> {
    let mut ids = migration::coverage(store, route, source, dest)?.hold;
    // The review view also calls attention to a coincidental overlap.
    // A real appointment can still fill the uncovered pieces around that hold.
    let linked = migration::linked_outputs(store, route, source)?;
    for e in source.iter().filter(|e| {
        origin(e) == Origin::Original && !linked.contains(&e.id) && !migration::is_notion_block(e)
    }) {
        if dest.iter().all(|d| {
            !d.span.overlaps(&e.span) || d.span != e.span && !migration::is_notion_block(d)
        }) {
            ids.remove(&e.id);
        }
    }
    let keys: BTreeSet<_> = ids
        .iter()
        .flat_map(|id| (0..safety::MAX_FRAGMENTS).map(move |index| route.fragment_key(id, index)))
        .collect();
    changes.retain(|c| !keys.contains(&c.mirror.key));
    Ok(ids.len())
}
fn read_preview(
    store: &Store,
    route: &Route,
    model: &mut Option<Model>,
    viewer: Option<Viewer>,
    sources: &mut SourceSnapshots,
) -> Result<Value> {
    let w = sources.window.clone();
    let (api, audience) = destination(store, route, false)?;
    let source = sources.source(store, route)?;
    let dest = api.events(&route.to.calendar, &w)?;
    if !route.protected() {
        return Ok(
            json!({"route_id":route.id,"enabled":false,"rows":[],"state":"coexistence",
            "coexistence":true,"legacy_key":true,"provider_writes":0,
            "review":review_counts(store,route,&source,&dest,&w)?,"possible_existing_blocks":existing_blocks(route,&source,&dest)}),
        );
    }
    let mut changes = projection(store, route, &audience, &source, &dest, &w, model)?;
    let held = migration_holds(store, route, &source, &dest, &mut changes)?;
    let issues = review_counts(store, route, &source, &dest, &w)?;
    let coexistence = foreign_writer(
        store,
        route,
        &source,
        &dest,
        !route.enabled && viewer.is_none(),
    )?;
    if let Some(viewer) = viewer {
        let mut result = viewer_projection(&changes, viewer);
        result["held_for_migration"] = json!(held);
        return Ok(result);
    }
    let digest = route.approval(&audience)?;
    let token = store.preview_receipt(&route.id, &digest)?;
    Ok(
        json!({"route_id":route.id,"approval":token,"approval_valid_minutes":30,"window":w,
        "audience":audience,"rows":owner_suggestion::owner_rows(route,&changes,&source,model.as_mut()),"model":model.as_ref().filter(|_| route.policy.uses_classification(&audience)).and_then(|m| m.name.as_deref()),"enabled":route.enabled,
        "held_for_migration":held,"possible_existing_blocks":existing_blocks(route,&source,&dest),
        "review":issues,"coexistence":coexistence}),
    )
}
fn existing_blocks(route: &Route, source: &[Event], destination: &[Event]) -> Vec<Value> {
    // An identical interval may be a legacy blocker or an independent meeting.
    // Never adopt a foreign event or expose its title on the strength of a time match.
    let mut occupied = BTreeMap::new();
    for e in destination
        .iter()
        .filter(|e| !e.free && !e.declined && e.mirror_key.is_none())
    {
        *occupied
            .entry(calendar_sync_core::bounds(&e.span))
            .or_insert(0usize) += 1;
    }
    source
        .iter()
        .filter(|e| {
            !e.free && !e.declined && e.mirror_key.is_none() && !migration::is_notion_block(e)
        })
        .filter_map(|e| {
            let key = calendar_sync_core::bounds(&e.span);
            let count = occupied.get(&key)?;
            let reference = route.source_ref(&e.id);
            if route.excluded.contains(&reference) {
                return None;
            }
            Some(json!({
                "source_ref": reference, "start": key.0, "end": key.1,
                "all_day": key.2, "candidate_count": count
            }))
        })
        .collect()
}
fn viewer_projection(changes: &[Change], viewer: Viewer) -> Value {
    let mut intervals = Vec::new();
    for c in changes {
        if c.action == Action::Remove {
            continue;
        }
        let (start, end, all_day) = calendar_sync_core::bounds(&c.mirror.span);
        let title = if matches!(viewer, Viewer::Availability) {
            "Busy"
        } else {
            &c.mirror.title
        };
        intervals.push((all_day, start, end, title.to_owned()));
    }
    intervals.sort();
    let mut output: Vec<(bool, String, String, String)> = Vec::new();
    for (day, start, end, title) in intervals {
        if matches!(viewer, Viewer::Availability)
            && let Some(last) = output.last_mut()
            && day == last.0
            && start <= last.2
        {
            if end > last.2 {
                last.2 = end;
            }
            continue;
        }
        output.push((day, start, end, title));
    }
    json!({"rows":output.into_iter().map(|(day,start,end,title)|json!({"start":start,"end":end,"all_day":day,"title":title})).collect::<Vec<_>>()})
}
pub fn preview(store: &Store, id: Option<&str>, viewer: Option<Viewer>) -> Result<Value> {
    let mut model = None;
    let mut sources = SourceSnapshots::new();
    if let Some(id) = id {
        return read_preview(store, &store.route(id)?, &mut model, viewer, &mut sources);
    }
    let mut reports = Vec::new();
    for route in store.routes()? {
        reports.push(read_preview(
            store,
            &route,
            &mut model,
            viewer,
            &mut sources,
        )?);
    }
    Ok(json!({"routes":reports}))
}
pub fn enable(store: &Store, route: &Route, token: &str) -> Result<Value> {
    ensure!(
        route.protected(),
        "Restore or replace the legacy direction before enabling sync"
    );
    ensure!(
        store.account_proof(&route.from.account)? != store.account_proof(&route.to.account)?
            || route.from.calendar != route.to.calendar,
        "Two aliases select the same calendar"
    );
    let (_, audience) = destination(store, route, true)?;
    let mut r = route.clone();
    let digest = r.approval(&audience)?;
    store.consume_approval(&mut r, token, &digest)?;
    route_value(store, &r)
}

trait Writer {
    fn guard(&mut self, guard: Rc<dyn Fn() -> Result<()>>);
    fn write(&self, dest: &str, m: &Mirror, previous: Option<&Receipt>) -> Result<Receipt>;
    fn delete(&self, dest: &str, key: &str, previous: &Receipt) -> Result<()>;
    fn redact(&self, dest: &str, key: &str, previous: &Receipt) -> Result<Option<Receipt>>;
    fn lookup(&self, dest: &str, key: &str, previous: Option<&Receipt>) -> Result<Option<Event>>;
}
impl Writer for Provider {
    fn guard(&mut self, guard: Rc<dyn Fn() -> Result<()>>) {
        self.set_write_guard(guard)
    }
    fn write(&self, dest: &str, m: &Mirror, r: Option<&Receipt>) -> Result<Receipt> {
        self.put(dest, m, r)
    }
    fn delete(&self, dest: &str, key: &str, r: &Receipt) -> Result<()> {
        self.remove(dest, key, r)
    }
    fn redact(&self, dest: &str, key: &str, r: &Receipt) -> Result<Option<Receipt>> {
        Provider::redact(self, dest, key, r)
    }
    fn lookup(&self, dest: &str, key: &str, r: Option<&Receipt>) -> Result<Option<Event>> {
        self.lookup_owned(dest, key, r)
    }
}
#[derive(Default)]
struct Recovery {
    unresolved: BTreeSet<String>,
    confirmed: BTreeMap<String, (Tracked, Option<String>)>,
}
fn recover(store: &Store, route: &Route, api: &impl Writer, lease: &Lease) -> Result<Recovery> {
    let mut recovery = Recovery::default();
    let mut journal = lease.journal(&route.id)?;
    for removed in journal.removed {
        store.forget(&route.id, &removed)?;
    }
    for item in journal.confirmed {
        let key = item.mirror.key.clone();
        let remote = journal.sources.remove(&key);
        store.import_receipt(&route.id, &item, remote.as_deref())?;
        recovery.confirmed.insert(key, (item, remote));
    }
    for pending in journal.pending {
        if !pending.issued {
            lease.release_unsent(&pending)?;
            continue;
        }
        let key = &pending.intent.mirror.key;
        let mut event = api.lookup(&route.to.calendar, key, pending.intent.previous.as_ref())?;
        let replaced = event.is_none()
            && pending.intent.previous.is_some()
            && matches!(pending.intent.kind, Kind::Put);
        if replaced {
            event = api.lookup(&route.to.calendar, key, None)?;
        }
        let proof = event.map(coordination::witness).transpose()?;
        if !coordination::proves(&pending.intent, proof.as_ref(), replaced) {
            recovery.unresolved.insert(key.clone());
            continue;
        }
        lease.recover(&pending, proof.clone(), replaced)?;
        if let Some(t) = proof {
            let remote = pending.intent.source_remote;
            store.import_receipt(&route.id, &t, remote.as_deref())?;
            recovery.confirmed.insert(key.clone(), (t, remote));
        } else {
            recovery.confirmed.remove(key);
            store.forget(&route.id, key)?;
        }
    }
    Ok(recovery)
}
fn apply(
    store: &Store,
    route: &Route,
    dest: &mut impl Writer,
    changes: &[Change],
    lease: &Lease,
    confirmed: &BTreeMap<String, (Tracked, Option<String>)>,
) -> Result<()> {
    for item in changes {
        let previous = item.previous.as_ref();
        let source_remote = if item.action == Action::Remove {
            None
        } else {
            store.source_remote(&route.id, &item.mirror.key)?
        };
        if item.action == Action::Keep {
            let t = Tracked {
                mirror: item.mirror.clone(),
                receipt: previous.context("Missing observed mirror receipt")?.clone(),
            };
            // The authority's verified journal already contains most unchanged events.
            // One route-level read suffices even on calendars with thousands of copies.
            if confirmed.get(&t.mirror.key).is_none_or(|(r, id)| {
                r.mirror != t.mirror || r.receipt != t.receipt || *id != source_remote
            }) {
                lease.adopt(&route.id, &t, source_remote)?;
                store.remember(&route.id, &t)?;
            }
            continue;
        }
        let kind = if item.action == Action::Remove && !route.enabled {
            Kind::Retire
        } else if item.action == Action::Remove {
            Kind::Delete
        } else {
            Kind::Put
        };
        let pair = if item.action == Action::Remove && route.enabled {
            let tracked = store.tracked(&route.id)?;
            let siblings: Vec<_> = tracked
                .values()
                .filter(|v| v.mirror.key != item.mirror.key && v.mirror.span == item.mirror.span)
                .collect();
            if siblings.is_empty() {
                ensure!(
                    item.status != "Confirmed redundant block",
                    "Surviving block missing"
                );
                None
            } else {
                ensure!(
                    siblings.len() == 1 && item.status == "Confirmed redundant block",
                    "Review overlapping owned blocks"
                );
                crate::review::managed::retirement_authorized(store, route, &item.mirror.key)?;
                let keep = siblings[0];
                let read = dest
                    .lookup(&route.to.calendar, &keep.mirror.key, Some(&keep.receipt))?
                    .context("Survivor not found")?;
                ensure!(safety::exact(keep, &read), "Survivor changed during review");
                Some(keep.clone())
            }
        } else {
            None
        };
        let op = lease.reserve(Intent {
            route: route.id.clone(),
            source_remote,
            mirror: item.mirror.clone(),
            previous: previous.cloned(),
            kind,
        })?;
        dest.guard(op.guard());
        if item.action == Action::Remove {
            op.observed(dest.delete(
                &route.to.calendar,
                &item.mirror.key,
                previous.context("Missing ownership receipt")?,
            ))?;
            if let Some(keep) = pair {
                let read = dest
                    .lookup(&route.to.calendar, &keep.mirror.key, Some(&keep.receipt))?
                    .context("Confirm the surviving block")?;
                ensure!(
                    safety::exact(&keep, &read)
                        && dest
                            .lookup(&route.to.calendar, &item.mirror.key, previous)?
                            .is_none(),
                    "Verify retirement before another attempt"
                );
                crate::review::managed::record_survivor(store, route, &item.mirror.key, &keep)?;
            }
            op.finish(None)?;
            store.forget(&route.id, &item.mirror.key)?;
        } else {
            let receipt = op.observed(dest.write(&route.to.calendar, &item.mirror, previous))?;
            let t = Tracked {
                mirror: item.mirror.clone(),
                receipt,
            };
            op.finish(Some(t.clone()))?;
            store.remember(&route.id, &t)?;
        }
    }
    Ok(())
}
fn redact_tracked(
    store: &Store,
    route: &Route,
    api: &mut impl Writer,
    lease: &Lease,
    mut t: Tracked,
) -> Result<Option<Receipt>> {
    t.mirror.title = "Busy".into();
    let key = t.mirror.key.clone();
    let op = lease.reserve(Intent {
        route: route.id.clone(),
        source_remote: store.source_remote(&route.id, &key)?,
        mirror: t.mirror.clone(),
        previous: Some(t.receipt.clone()),
        kind: Kind::Redact,
    })?;
    api.guard(op.guard());
    let receipt = op.observed(api.redact(&route.to.calendar, &key, &t.receipt))?;
    if let Some(ref receipt) = receipt {
        t.receipt = receipt.clone();
        op.finish(Some(t.clone()))?;
        store.remember(&route.id, &t)?;
    } else {
        op.finish(None)?;
        store.forget(&route.id, &key)?;
    }
    Ok(receipt)
}
fn redact(
    store: &Store,
    route: &Route,
    api: &mut impl Writer,
    dest: &mut Vec<Event>,
    lease: &Lease,
    held: &BTreeSet<String>,
) -> Result<()> {
    let mut outstanding = store.tracked(&route.id)?;
    let prefix = route.prefix();
    let mut disappeared = BTreeSet::new();
    for event in dest.iter_mut() {
        if let Some(key) = event
            .mirror_key
            .as_ref()
            .filter(|key| key.starts_with(&prefix))
        {
            let Some(prior) = outstanding.remove(key) else {
                continue;
            };
            ensure!(
                safety::exact(&prior, event),
                "Review the changed block before redacting it"
            );
            if event.title == "Busy" || held.contains(key) {
                continue;
            }
            let t = Tracked {
                receipt: Receipt {
                    id: event.remote_id.clone(),
                    etag: event.etag.clone().context("Missing destination revision")?,
                },
                mirror: Mirror {
                    key: key.clone(),
                    span: event.span.clone(),
                    title: "Busy".into(),
                    mobile_link: event.mobile_link.clone(),
                },
            };
            if let Some(receipt) = redact_tracked(store, route, api, lease, t)? {
                event.title = "Busy".into();
                event.etag = Some(receipt.etag);
            } else {
                disappeared.insert(key.clone());
            }
        }
    }
    dest.retain(|e| {
        !e.mirror_key
            .as_ref()
            .is_some_and(|k| disappeared.contains(k))
    });
    for t in outstanding
        .into_values()
        .filter(|t| t.mirror.title != "Busy" && !held.contains(&t.mirror.key))
    {
        redact_tracked(store, route, api, lease, t)?;
    }
    Ok(())
}
fn suspend_rich_titles(store: &Store, route: &mut Route) -> Result<()> {
    if route.approved.take().is_some() {
        store.save_route(route)?;
    }
    // This only narrows this pass. The owner’s configured policy still appears in the next preview.
    route.policy = Policy::default();
    Ok(())
}
fn sync_one(
    store: &Store,
    route: &Route,
    model: &mut Option<Model>,
    sources: &mut SourceSnapshots,
    lease: &mut Lease,
) -> Result<Value> {
    ensure!(
        route.enabled,
        "This route is paused. Preview and enable it before syncing."
    );
    let w = sources.window.clone();
    let (mut dest_api, audience) = destination(store, route, true)?;
    let Recovery {
        unresolved: held,
        confirmed,
    } = recover(store, route, &dest_api, lease)?;
    let mut dest = dest_api.events(&route.to.calendar, &w)?;
    let source = sources.source(store, route)?;
    if !route.protected() || foreign_writer(store, route, &source, &dest, false)? {
        let report = json!({"route_id":route.id,"state":"coexistence","provider_writes":0,
            "review":review_counts(store,route,&source,&dest,&w)?,"legacy_key":!route.protected()});
        store.report(&route.id, "coexistence", &report)?;
        return Ok(report);
    }
    if !held.is_empty() {
        let report = json!({"route_id":route.id,"state":"pending_readback","provider_writes":0,"pending_readback":held.len()});
        store.report(&route.id, "pending_readback", &report)?;
        return Ok(report);
    }
    let mut effective = route.clone();
    let mut approval_changed = route.approved.as_deref() != Some(&route.approval(&audience)?);
    if approval_changed {
        suspend_rich_titles(store, &mut effective)?;
        lease.refresh_policy(store)?;
        redact(store, route, &mut dest_api, &mut dest, lease, &held)?;
    }
    let mut changes = projection(store, &effective, &audience, &source, &dest, &w, model)?;
    // Inference can take minutes on a laptop. Re-read the title audience
    // after that work, before publishing a descriptive label.
    if !approval_changed
        && changes
            .iter()
            .any(|c| c.action != Action::Remove && c.mirror.title != "Busy")
    {
        let (_, current) = destination(store, route, true)?;
        if route.approved.as_deref() != Some(&route.approval(&current)?) {
            approval_changed = true;
            suspend_rich_titles(store, &mut effective)?;
            lease.refresh_policy(store)?;
            redact(store, route, &mut dest_api, &mut dest, lease, &held)?;
            changes = projection(store, &effective, &current, &source, &dest, &w, model)?;
        }
    }
    let migration_held = migration_holds(store, route, &source, &dest, &mut changes)?;
    changes.retain(|item| !held.contains(&item.mirror.key));
    let review = review_counts(store, route, &source, &dest, &w)?;
    let shared_coverage = changes
        .iter()
        .filter(|c| c.action == Action::Keep && c.source_ref.is_none())
        .count();
    let withheld =
        shared_coverage + verify_plan(store, route, &source, &dest, &mut changes, &w, sources)?;
    if changes.iter().any(|c| c.action != Action::Keep) {
        let attempt_status = coordination::status(store)?;
        check_allowance(route, &changes, &attempt_status["write_attempts"])?;
    }
    apply(store, route, &mut dest_api, &changes, lease, &confirmed)?;
    let mut counts = BTreeMap::from([("create", 0), ("update", 0), ("keep", 0), ("remove", 0)]);
    for c in &changes {
        let key = match c.action {
            Action::Create => "create",
            Action::Update => "update",
            Action::Keep => "keep",
            Action::Remove => "remove",
        };
        *counts.get_mut(key).unwrap() += 1;
    }
    let fallback = changes
        .iter()
        .filter(|c| {
            c.status.contains("model") && c.status != "Local model"
                || c.status == "Uncertain classification"
        })
        .count();
    let state = if !held.is_empty() {
        "pending_readback"
    } else if approval_changed {
        "audience_changed"
    } else if withheld > 0
        || review["ambiguous"] != 0
        || review["managed"] != 0
        || migration_held > 0
    {
        "review_needed"
    } else if fallback > 0 {
        "generic_fallback"
    } else {
        "current"
    };
    let report = json!({"route_id":route.id,"state":state,"review":review,"withheld":withheld,"counts":counts,"generic_fallback":fallback,"pending_readback":held.len(),"held_for_migration":migration_held});
    store.report(&route.id, state, &report)?;
    Ok(report)
}
pub fn settle_observation(store: &Store) -> Result<Value> {
    let _lock = store.lock()?;
    let status = coordination::status(store)?;
    ensure!(
        status["observing"] == true,
        "Enable shared observation to verify outstanding operations without syncing"
    );
    passive(store, status)
}
fn passive(store: &Store, status: Value) -> Result<Value> {
    let before = status["in_flight"].as_u64().unwrap_or(0);
    if before == 0 || status["enrolled"] != true || status["observing"] != true {
        return Ok(json!({"observation":true,"synced":[],"errors":[],"coordination":status}));
    }
    let observer = Lease::observer(store, &status)?;
    let mut errors = Vec::new();
    for route in store.routes()? {
        let result = (|| -> Result<()> {
            if observer.journal(&route.id)?.pending.is_empty() {
                return Ok(());
            }
            let mut api = Provider::open(&store.provider_account(&route.to.account)?)?;
            api.set_write_guard(Rc::new(|| {
                anyhow::bail!("Shared observation forbids calendar mutations")
            }));
            recover(store, &route, &api, &observer)?;
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(json!({"route_id":route.id,"error":error.to_string()}));
        }
    }
    let after = coordination::status(store)?;
    Ok(
        json!({"observation":true,"synced":[],"errors":errors,"settled":before.saturating_sub(after["in_flight"].as_u64().unwrap_or(before)),"coordination":after}),
    )
}
pub fn sync(store: &Store, id: Option<&str>) -> Result<Value> {
    let _lock = store.lock()?;
    if migration::observing(store)? {
        return match coordination::status(store) {
            Ok(status) => passive(store, status),
            Err(e) => Ok(
                json!({"synced":[],"errors":[],"observation":true,"authority_unavailable":e.to_string()}),
            ),
        };
    }
    let status = coordination::status(store)?;
    if status["observing"] == true {
        return passive(store, status);
    }
    if status["enrolled"] != true {
        return Ok(
            json!({"synced":[],"errors":[],"observation":status["observing"],"coordination":status}),
        );
    }
    coordination::refresh_standby(store, &status)?;
    if status["role"] == "standby"
        && status["holder"].is_string()
        && status["expires"].as_i64() > status["authority_time"].as_i64()
    {
        return Ok(
            json!({"synced":[],"errors":[],"coordination":coordination::standby_present(store)?}),
        );
    }
    store.prune_cache()?;
    let routes = match id {
        Some(id) => vec![store.route(id)?],
        None => store.routes()?.into_iter().filter(|r| r.enabled).collect(),
    };
    if routes.is_empty() {
        return Ok(json!({"synced": [], "errors": []}));
    }
    let mut model = None;
    let mut complete = Vec::new();
    let mut sources = SourceSnapshots::new();
    let mut errors = Vec::new();
    // A machine that also cannot reach the providers must not claim a failed-over lease.
    // First grants and takeovers require the complete source and a writable destination for each direction.
    if status["role"] != "writer" {
        for route in &routes {
            sources.source(store, route)?;
            let (api, _) = destination(store, route, true)?;
            api.events(&route.to.calendar, &sources.window)?;
        }
    }
    let Some(mut lease) = Lease::acquire(store, &status)? else {
        return Ok(json!({"synced":[],"errors":[],"coordination":coordination::status(store)?}));
    };
    for route in routes {
        match sync_one(store, &route, &mut model, &mut sources, &mut lease) {
            Ok(v) => complete.push(v),
            Err(e) => {
                let last = e.to_string();
                store.report(&route.id, "blocked", &last)?;
                errors.push(json!({"route_id":route.id,"error":last}));
            }
        }
    }
    let all = id.is_none() || store.routes()?.iter().filter(|r| r.enabled).count() == 1;
    let coverage = errors.is_empty()
        && complete
            .iter()
            .all(|v| matches!(v["state"].as_str(), Some("current" | "generic_fallback")));
    lease.progress(all && !complete.is_empty(), all.then_some(coverage))?;
    Ok(json!({"synced":complete,"errors":errors}))
}
pub fn retire(store: &Store, route: &Route) -> Result<()> {
    // The route command holds Store::lock across retirement and local configuration deletion.
    ensure!(
        !migration::observing(store)?,
        "Cannot retire mirrored blocks during observation"
    );
    let status = coordination::status(store)?;
    let lease = Lease::acquire(store, &status)?
        .context("Retiring mirrored blocks requires the elected sync computer")?;
    let (mut api, _) = destination(store, route, true)?;
    let recovery = recover(store, route, &api, &lease)?;
    ensure!(
        recovery.unresolved.is_empty(),
        "Retirement is waiting for exact provider readback"
    );
    let w = window();
    let destination = api.events(&route.to.calendar, &w)?;
    let changes = retirement_changes(route, &destination, store.tracked(&route.id)?, &w)?;
    ensure!(!route.enabled, "Pause the direction before retiring it");
    if !changes.is_empty() {
        let digest = retirement_digest(route, &changes)?;
        ensure!(store.db().execute("DELETE FROM retirement_previews WHERE route=?1 AND digest=?2 AND expires>unixepoch()",[&route.id,&digest])?==1,
            "Preview the exact current retirement while paused, then confirm within 15 minutes");
    }
    apply(
        store,
        route,
        &mut api,
        &changes,
        &lease,
        &recovery.confirmed,
    )
}

fn retirement_digest(route: &Route, changes: &[Change]) -> Result<String> {
    let rows: Vec<_> = changes.iter().map(|c| (&c.mirror, &c.previous)).collect();
    Ok(fingerprint(&[
        "retirement-v2",
        &route.id,
        &serde_json::to_string(&rows)?,
    ]))
}

fn retirement_changes(
    route: &Route,
    destination: &[Event],
    mut tracked: BTreeMap<String, Tracked>,
    w: &Window,
) -> Result<Vec<Change>> {
    let mut changes = reconcile(
        route,
        &Audience::Unknown,
        &[],
        destination,
        &tracked,
        w,
        |_| Decision::unknown("Cleanup"),
    )?;
    for c in &changes {
        tracked.remove(&c.mirror.key);
    }
    let prefix = route.prefix();
    for (key, t) in tracked {
        ensure!(
            route.protected() && key == t.mirror.key && key.starts_with(&prefix),
            "Saved ownership evidence belongs to another direction"
        );
        changes.push(Change {
            action: Action::Remove,
            mirror: t.mirror,
            previous: Some(t.receipt),
            source_ref: None,
            status: "Remove route".into(),
        });
    }
    Ok(changes)
}

pub fn retirement_preview(store: &Store, route: &Route) -> Result<Value> {
    let w = window();
    let (api, _) = destination(store, route, false)?;
    let events = api.events(&route.to.calendar, &w)?;
    let visible: BTreeSet<_> = events
        .iter()
        .filter_map(|e| e.mirror_key.as_deref())
        .collect();
    let mut tracked = store.tracked(&route.id)?;
    let (pending, warning) = match coordination::retirement_evidence(store, &route.id) {
        Ok(shared) => {
            for key in shared.removed {
                tracked.remove(&key);
            }
            for t in shared.confirmed {
                tracked.insert(t.mirror.key.clone(), t);
            }
            (Some(shared.pending), None)
        }
        Err(error) => (
            None,
            Some(format!("Shared receipts could not be checked: {error}")),
        ),
    };
    let mut rows = Vec::new();
    let changes = retirement_changes(route, &events, tracked, &w)?;
    if !route.enabled && pending == Some(0) {
        let digest = retirement_digest(route, &changes)?;
        store.db().execute(
            "INSERT OR REPLACE INTO retirement_previews VALUES(?1,?2,unixepoch()+900)",
            [&route.id, &digest],
        )?;
    }
    for c in changes {
        let receipt = c.previous.context("Missing destination evidence")?;
        let (start, end, all_day) = calendar_sync_core::bounds(&c.mirror.span);
        let verification = if visible.contains(c.mirror.key.as_str()) {
            "visible_marker"
        } else {
            "saved_receipt"
        };
        rows.push(
            json!({"key":c.mirror.key,"id":receipt.id,"title":c.mirror.title,
            "start":start,"end":end,"all_day":all_day,"verification":verification}),
        );
    }
    rows.sort_by(|a, b| {
        (a["start"].as_str(), a["key"].as_str()).cmp(&(b["start"].as_str(), b["key"].as_str()))
    });
    Ok(
        json!({"route_id":route.id,"dry_run":true,"provider_writes":0,"count":rows.len(),
        "would_remove":rows,"window":w,"pending_work":pending,"coverage_complete":pending==Some(0),"warning":warning}),
    )
}

fn foreign_writer(
    store: &Store,
    route: &Route,
    source: &[Event],
    dest: &[Event],
    preview: bool,
) -> Result<bool> {
    let mut changed = false;
    for (side, events) in [("from", source), ("to", dest)] {
        for e in events.iter().filter(|e| migration::is_notion_block(e)) {
            let digest = fingerprint(&[
                "coexistence-v1",
                side,
                &e.id,
                &serde_json::to_string(&(e.etag.as_ref(), &e.span))?,
            ]);
            changed |= !store.observe_copy(&route.id, &digest, preview)?;
        }
    }
    Ok(changed)
}

fn review_counts(
    store: &Store,
    route: &Route,
    source: &[Event],
    dest: &[Event],
    w: &Window,
) -> Result<Value> {
    let local = route.enabled && crate::review::available(store)?;
    let routes = if local { store.routes()? } else { vec![] };
    let now = Utc::now();
    let mut ambiguous = 0;
    let mut omitted = 0;
    let mut unresolved = Vec::new();
    let mut busy: Vec<_> = dest
        .iter()
        .filter(|e| occupied(e))
        .map(|e| e.span.clone())
        .collect();
    for event in source.iter().filter(|e| occupied(e)) {
        match origin(event) {
            Origin::Original => continue,
            Origin::Output => {
                omitted += 1;
                continue;
            }
            Origin::Ambiguous
                if event.span.window().end <= now
                    || crate::review::intentionally_local(store, &routes, &route.from, event)? =>
            {
                continue;
            }
            Origin::Ambiguous => ambiguous += 1,
        }
        for span in safety::gaps(&event.span, &busy)? {
            let w = span.window();
            let minutes = (w.end - w.start).num_minutes();
            unresolved.push(json!({"start":w.start,"end":w.end,"minutes":minutes}));
            busy.push(span);
        }
    }
    let mut managed = 0;
    if local {
        // The status report shares case derivation with the queue. It must not
        // contact providers again or authorize a restoration from a listing.
        let plan =
            crate::review::managed::inspect(store, route, source, dest, w, true, now, |_| false)?;
        for row in plan.items.iter().filter(|v| v["decision"].is_null()) {
            managed += 1;
            for pair in row["destinations"][0]["intervals"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let [start, end] = serde_json::from_value(pair.clone())?;
                let span = calendar_sync_providers::Span::Timed { start, end };
                for part in safety::gaps(&span, &busy)? {
                    let interval = part.window();
                    let minutes = ((interval.end - interval.start).num_seconds() + 59) / 60;
                    unresolved
                        .push(json!({"start":interval.start,"end":interval.end,"minutes":minutes}));
                    busy.push(part);
                }
            }
        }
    }
    let minutes: i64 = unresolved
        .iter()
        .filter_map(|v| v["minutes"].as_i64())
        .sum();
    Ok(
        json!({"ambiguous":ambiguous,"managed":managed,"excluded_outputs":omitted,"possible_uncovered_minutes":minutes,
        "unresolved":unresolved,"complete_scan":Utc::now()}),
    )
}

fn check_allowance(route: &Route, changes: &[Change], usage: &Value) -> Result<()> {
    let additions = changes
        .iter()
        .filter(|c| matches!(c.action, Action::Create | Action::Update))
        .count() as u64;
    let retirements = changes
        .iter()
        .filter(|c| c.action == Action::Remove)
        .count() as u64;
    let key = fingerprint(&["destination-budget", &route.to.account, &route.to.calendar]);
    let prior = usage["destinations"][key].as_u64().unwrap_or(0);
    ensure!(
        usage["destinations"].is_object()
            && additions + prior <= 5
            && additions + usage["total"].as_u64().unwrap_or(12) <= 12
            && retirements + usage["retirements"].as_u64().unwrap_or(2) <= 2,
        "This plan exceeds the ten-minute unattended allowance. Review the batch before syncing"
    );
    Ok(())
}

/// Re-check the source and the other directions' commitments independently
/// of the projector. A stale calculation cannot authorize a missing original.
fn verify_plan(
    store: &Store,
    route: &Route,
    source: &[Event],
    dest: &[Event],
    changes: &mut Vec<Change>,
    w: &Window,
    sources: &mut SourceSnapshots,
) -> Result<usize> {
    let mut expected = BTreeMap::new();
    let linked = migration::linked_outputs(store, route, source)?;
    for e in source.iter().filter(|e| {
        origin(e) == Origin::Original
            && !linked.contains(&e.id)
            && !route.excluded.contains(&route.source_ref(&e.id))
    }) {
        expected.insert(route.source_ref(&e.id), e);
    }
    let mut pending = Vec::new();
    let prior = store.tracked(&route.id)?;
    let mut sibling = Vec::new();
    if changes
        .iter()
        .any(|c| matches!(c.action, Action::Update | Action::Remove))
    {
        for other in store
            .routes()?
            .into_iter()
            .filter(|r| r.enabled && r.id != route.id && r.to == route.to)
        {
            let rows = sources.source(store, &other)?;
            sibling.extend(
                rows.iter()
                    .filter(|e| {
                        occupied(e)
                            && origin(e) == Origin::Original
                            && !other.excluded.contains(&other.source_ref(&e.id))
                    })
                    .map(|e| e.span.clone()),
            );
        }
    }
    let mutations = changes.iter().any(|c| c.action != Action::Keep);
    let api = if mutations {
        let api = Provider::open(&store.provider_account(&route.from.account)?)?;
        let mut reread = api.events(&route.from.calendar, w)?;
        crate::review::annotate(store, &route.from, &mut reread)?;
        // Other directions in the same pass may have added private outputs.
        // Compare every eligible or unresolved occurrence, never feed outputs back.
        let index: BTreeMap<_, _> = reread
            .iter()
            .filter(|e| origin(e) != Origin::Output)
            .map(|e| (&e.id, e))
            .collect();
        let mut inputs = source.iter().filter(|e| origin(e) != Origin::Output);
        ensure!(
            inputs.clone().count() == index.len() && inputs.all(|e| index.get(&e.id) == Some(&e)),
            "Source changed during planning. Re-read before syncing"
        );
        Some(api)
    } else {
        None
    };
    let now = Utc::now().timestamp();
    for c in changes.iter() {
        let key = &c.mirror.key;
        ensure!(
            c.source_ref.is_some() || matches!(c.action, Action::Keep | Action::Remove),
            "A proposed block is missing its original"
        );
        if let Some(reference) = &c.source_ref {
            let e = expected
                .get(reference)
                .context("An output or uncertain entry cannot be a source")?;
            ensure!(
                occupied(e)
                    && (0..safety::MAX_FRAGMENTS).any(|i| route.fragment_key(&e.id, i) == *key)
                    && safety::gaps(&c.mirror.span, std::slice::from_ref(&e.span))?.is_empty(),
                "A proposed block falls outside its verified original"
            );
            store.note_origin(&route.id, key, &e.remote_id)?;
        }
        if c.action == Action::Keep {
            continue;
        }
        if c.action != Action::Remove {
            ensure!(
                !dest.iter().any(|e| occupied(e)
                    && e.mirror_key.as_ref() != Some(key)
                    && e.span.overlaps(&c.mirror.span)),
                "Review the existing destination coverage before creating a block"
            );
        }
        if c.action == Action::Create {
            continue;
        }
        let t = prior.get(key).context("Missing independent receipt")?;
        ensure!(
            dest.iter().filter(|e| safety::exact(t, e)).count() == 1
                && Some(&t.receipt) == c.previous.as_ref(),
            "An existing block changed. Review before updating"
        );
        let remaining = if c.action == Action::Update {
            safety::gaps(&t.mirror.span, std::slice::from_ref(&c.mirror.span))?
        } else {
            vec![t.mirror.span.clone()]
        };
        if remaining
            .iter()
            .any(|p| sibling.iter().any(|span| span.overlaps(p)))
        {
            pending.push(key.clone());
            continue;
        }
        if c.action == Action::Remove {
            // A disappearance can also be a moved occurrence or a rolling window.
            let still_seen = expected
                .values()
                .find(|e| (0..safety::MAX_FRAGMENTS).any(|i| route.fragment_key(&e.id, i) == *key));
            let confirmed = if let Some(event) = still_seen {
                store.note_origin(&route.id, key, &event.remote_id)?;
                true
            } else if source.is_empty()
                || t.mirror.span.window().start < w.start
                || t.mirror.span.window().end > w.end
            {
                false
            } else if let Some(remote) = store.missing_origin(&route.id, key, now)? {
                api.as_ref()
                    .context("Source unavailable")?
                    .absent(&route.from.calendar, &remote)?
            } else {
                false
            };
            if !confirmed {
                pending.push(key.clone());
            }
        }
    }
    changes.retain(|c| !pending.contains(&c.mirror.key));
    Ok(pending.len())
}
