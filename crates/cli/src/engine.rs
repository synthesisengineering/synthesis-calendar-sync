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
    Action, Change, Decision, Policy, Route, Tracked, model::Model, reconcile, rows,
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
        let events = Rc::new(
            Provider::open(&store.provider_account(&route.from.account)?)?
                .events(&route.from.calendar, &self.window)?,
        );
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
    if !route.policy.uses_classification(audience) {
        return reconcile(route, audience, source, dest, &tracked, w, |_| {
            Decision::unknown("Busy-only visibility")
        });
    }
    let mut decisions = BTreeMap::new();
    for event in source.iter().filter(|e| {
        !e.free
            && !e.declined
            && e.mirror_key.is_none()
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
                let value = model.classify(event);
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
    let ids = migration::coverage(store, route, source, dest)?.hold;
    let keys: BTreeSet<_> = ids
        .iter()
        .map(|id| format!("scs1-{}-{}", route.id, route.source_ref(id)))
        .collect();
    let count = changes.len();
    changes.retain(|c| !keys.contains(&c.mirror.key));
    Ok(count - changes.len())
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
    let mut changes = projection(store, route, &audience, &source, &dest, &w, model)?;
    let held = migration_holds(store, route, &source, &dest, &mut changes)?;
    if let Some(viewer) = viewer {
        let mut result = viewer_projection(&changes, viewer);
        result["held_for_migration"] = json!(held);
        return Ok(result);
    }
    let digest = route.approval(&audience)?;
    let token = store.preview_receipt(&route.id, &digest)?;
    Ok(
        json!({"route_id":route.id,"approval":token,"approval_valid_minutes":30,"window":w,
        "audience":audience,"rows":rows(route,&changes),"model":model.as_ref().filter(|_| route.policy.uses_classification(&audience)).and_then(|m| m.name.as_deref()),"enabled":route.enabled,
        "held_for_migration":held,"possible_existing_blocks":existing_blocks(route,&source,&dest)}),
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
    confirmed: BTreeMap<String, Tracked>,
}
fn recover(store: &Store, route: &Route, api: &impl Writer, lease: &Lease) -> Result<Recovery> {
    let mut recovery = Recovery::default();
    let journal = lease.journal(&route.id)?;
    for removed in journal.removed {
        store.forget(&route.id, &removed)?;
    }
    for item in journal.confirmed {
        store.remember(&route.id, &item)?;
        recovery.confirmed.insert(item.mirror.key.clone(), item);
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
            store.remember(&route.id, &t)?;
            recovery.confirmed.insert(key.clone(), t);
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
    confirmed: &BTreeMap<String, Tracked>,
) -> Result<()> {
    for item in changes {
        let previous = item.previous.as_ref();
        if item.action == Action::Keep {
            let t = Tracked {
                mirror: item.mirror.clone(),
                receipt: previous.context("Missing observed mirror receipt")?.clone(),
            };
            // The authority's verified journal already contains most unchanged events.
            // One route-level read suffices even on calendars with thousands of copies.
            if confirmed
                .get(&t.mirror.key)
                .is_none_or(|r| r.mirror != t.mirror || r.receipt != t.receipt)
            {
                lease.adopt(&route.id, &t)?;
                store.remember(&route.id, &t)?;
            }
            continue;
        }
        let kind = if item.action == Action::Remove {
            Kind::Delete
        } else {
            Kind::Put
        };
        let op = lease.reserve(Intent {
            route: route.id.clone(),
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
    let prefix = format!("scs1-{}-", route.id);
    let mut disappeared = BTreeSet::new();
    for event in dest.iter_mut() {
        if let Some(key) = event
            .mirror_key
            .as_ref()
            .filter(|key| key.starts_with(&prefix))
        {
            outstanding.remove(key);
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
    let mut effective = route.clone();
    let mut approval_changed = route.approved.as_deref() != Some(&route.approval(&audience)?);
    if approval_changed {
        suspend_rich_titles(store, &mut effective)?;
        lease.refresh_policy(store)?;
        redact(store, route, &mut dest_api, &mut dest, lease, &held)?;
    }
    let source = sources.source(store, route)?;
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
    } else if fallback > 0 {
        "generic_fallback"
    } else {
        "current"
    };
    let report = json!({"route_id":route.id,"state":state,"counts":counts,"generic_fallback":fallback,"pending_readback":held.len(),"held_for_migration":migration_held});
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
    let coverage = errors.is_empty() && complete.iter().all(|v| v["state"] != "pending_readback");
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
    apply(
        store,
        route,
        &mut api,
        &changes,
        &lease,
        &recovery.confirmed,
    )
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
    let prefix = format!("scs1-{}-", route.id);
    for (key, t) in tracked {
        ensure!(
            key == t.mirror.key && key.starts_with(&prefix),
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
    for c in retirement_changes(route, &events, tracked, &w)? {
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
