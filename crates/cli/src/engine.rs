#[cfg(test)]
#[path = "engine_tests.rs"]
mod verification;

use crate::{Viewer, route_value, store::Store};
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{
    Action, Change, Decision, Policy, Route, Tracked, model::Model, reconcile, rows,
};
use calendar_sync_providers::{Audience, Event, Mirror, Provider, Receipt, Window};
use chrono::{Days, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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
fn destination(store: &Store, route: &Route) -> Result<(Provider, Audience)> {
    let api = Provider::open(&store.provider_account(&route.to.account)?)?;
    let cal = api
        .calendars()?
        .into_iter()
        .find(|c| c.id == route.to.calendar)
        .context("Destination calendar is no longer visible")?;
    ensure!(cal.writable, "Destination calendar is read-only");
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
    model: &mut Model,
) -> Result<Vec<Change>> {
    let tracked = store.tracked(&route.id)?;
    let mut decisions = BTreeMap::new();
    for event in source.iter().filter(|e| {
        !e.free
            && !e.declined
            && e.mirror_key.is_none()
            && !route.excluded.contains(&route.source_ref(&e.id))
    }) {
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
fn read_preview(
    store: &Store,
    route: &Route,
    model: &mut Model,
    viewer: Option<Viewer>,
    sources: &mut SourceSnapshots,
) -> Result<Value> {
    let w = sources.window.clone();
    let (api, audience) = destination(store, route)?;
    let source = sources.source(store, route)?;
    let dest = api.events(&route.to.calendar, &w)?;
    let changes = projection(store, route, &audience, &source, &dest, &w, model)?;
    if let Some(viewer) = viewer {
        return Ok(viewer_projection(&changes, viewer));
    }
    let digest = route.approval(&audience)?;
    let token = store.preview_receipt(&route.id, &digest)?;
    Ok(
        json!({"route_id":route.id,"approval":token,"approval_valid_minutes":30,"window":w,
        "audience":audience,"rows":rows(route,&changes),"model":model.name,"enabled":route.enabled,
        "possible_existing_blocks":existing_blocks(route,&source,&dest)}),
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
    source.iter().filter(|e|!e.free && !e.declined && e.mirror_key.is_none()).filter_map(|e|{
        let key=calendar_sync_core::bounds(&e.span);
        let count=occupied.get(&key)?;
        let reference=route.source_ref(&e.id);
        if route.excluded.contains(&reference){return None;}
        Some(json!({"source_ref":reference,"start":key.0,"end":key.1,"all_day":key.2,"candidate_count":count}))
    }).collect()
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
    let mut model = Model::discover()?;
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
    let (_, audience) = destination(store, route)?;
    let mut r = route.clone();
    let digest = r.approval(&audience)?;
    store.consume_approval(&mut r, token, &digest)?;
    route_value(store, &r)
}

trait Writer {
    fn write(&self, dest: &str, mirror: &Mirror, previous: Option<&Receipt>) -> Result<Receipt>;
    fn delete(&self, dest: &str, key: &str, previous: &Receipt) -> Result<()>;
}
impl Writer for Provider {
    fn write(&self, dest: &str, m: &Mirror, r: Option<&Receipt>) -> Result<Receipt> {
        self.put(dest, m, r)
    }
    fn delete(&self, dest: &str, key: &str, r: &Receipt) -> Result<()> {
        self.remove(dest, key, r)
    }
}
fn apply(store: &Store, route: &Route, dest: &impl Writer, changes: &[Change]) -> Result<()> {
    for item in changes {
        let previous = item.previous.as_ref();
        let receipt = match item.action {
            Action::Keep => previous
                .context("Expected the observed mirror revision")?
                .clone(),
            Action::Create | Action::Update => {
                dest.write(&route.to.calendar, &item.mirror, previous)?
            }
            Action::Remove => {
                dest.delete(
                    &route.to.calendar,
                    &item.mirror.key,
                    previous.context("Missing ownership receipt")?,
                )?;
                store.forget(&route.id, &item.mirror.key)?;
                continue;
            }
        };
        store.remember(
            &route.id,
            &Tracked {
                mirror: item.mirror.clone(),
                receipt,
            },
        )?;
    }
    Ok(())
}
fn redact(store: &Store, route: &Route, api: &Provider, dest: &mut Vec<Event>) -> Result<()> {
    // A lost or widened sharing grant cannot leave rich titles on known
    // blocks while a source is inaccessible. Do not change the occupied time.
    let mut outstanding = store.tracked(&route.id)?;
    let prefix = format!("scs1-{}-", route.id);
    let mut disappeared = std::collections::HashSet::new();
    for event in dest.iter_mut() {
        if let Some(key) = event.mirror_key.as_ref().filter(|k| k.starts_with(&prefix)) {
            outstanding.remove(key);
            if event.title == "Busy" {
                continue;
            }
            let previous = Receipt {
                id: event.remote_id.clone(),
                etag: event.etag.clone().context("Missing destination revision")?,
            };
            let mirror = Mirror {
                mobile_link: event.mobile_link.clone(),
                key: key.clone(),
                title: "Busy".into(),
                span: event.span.clone(),
            };
            if let Some(receipt) = api.redact(&route.to.calendar, key, &previous)? {
                event.title = mirror.title.clone();
                event.etag = Some(receipt.etag.clone());
                store.remember(&route.id, &Tracked { mirror, receipt })?;
            } else {
                disappeared.insert(key.clone());
                store.forget(&route.id, key)?;
            }
        }
    }
    dest.retain(|event| {
        !event
            .mirror_key
            .as_ref()
            .is_some_and(|key| disappeared.contains(key))
    });
    // A remembered item outside the listing is never blindly re-created by
    // an emergency downgrade. Its exact resource must still exist and be ours.
    for mut t in outstanding
        .into_values()
        .filter(|t| t.mirror.title != "Busy")
    {
        match api.redact(&route.to.calendar, &t.mirror.key, &t.receipt)? {
            Some(receipt) => {
                t.mirror.title = "Busy".into();
                t.receipt = receipt;
                store.remember(&route.id, &t)?;
            }
            None => store.forget(&route.id, &t.mirror.key)?,
        }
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
    model: &mut Model,
    sources: &mut SourceSnapshots,
) -> Result<Value> {
    ensure!(
        route.enabled,
        "This route is paused. Preview and enable it before syncing."
    );
    let w = sources.window.clone();
    let (dest_api, audience) = destination(store, route)?;
    let mut dest = dest_api.events(&route.to.calendar, &w)?;
    let mut effective = route.clone();
    let mut approval_changed = route.approved.as_deref() != Some(&route.approval(&audience)?);
    if approval_changed {
        suspend_rich_titles(store, &mut effective)?;
        redact(store, route, &dest_api, &mut dest)?;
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
        let (_, current) = destination(store, route)?;
        if route.approved.as_deref() != Some(&route.approval(&current)?) {
            approval_changed = true;
            suspend_rich_titles(store, &mut effective)?;
            redact(store, route, &dest_api, &mut dest)?;
            changes = projection(store, &effective, &current, &source, &dest, &w, model)?;
        }
    }
    apply(store, route, &dest_api, &changes)?;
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
    let state = if approval_changed {
        "audience_changed"
    } else if fallback > 0 {
        "generic_fallback"
    } else {
        "current"
    };
    let report =
        json!({"route_id":route.id,"state":state,"counts":counts,"generic_fallback":fallback});
    store.report(&route.id, state, &report)?;
    Ok(report)
}
pub fn sync(store: &Store, id: Option<&str>) -> Result<Value> {
    let _lock = store.lock()?;
    store.prune_cache()?;
    let routes = match id {
        Some(id) => vec![store.route(id)?],
        None => store.routes()?.into_iter().filter(|r| r.enabled).collect(),
    };
    if routes.is_empty() {
        return Ok(json!({"synced": [], "errors": []}));
    }
    let mut model = Model::discover()?;
    let mut complete = Vec::new();
    let mut sources = SourceSnapshots::new();
    let mut errors = Vec::new();
    for route in routes {
        match sync_one(store, &route, &mut model, &mut sources) {
            Ok(v) => complete.push(v),
            Err(e) => {
                let last = e.to_string();
                store.report(&route.id, "blocked", &last)?;
                errors.push(json!({"route_id":route.id,"error":last}));
            }
        }
    }
    Ok(json!({"synced":complete,"errors":errors}))
}
pub fn retire(store: &Store, route: &Route) -> Result<()> {
    let (api, _) = destination(store, route)?;
    let w = window();
    let destination = api.events(&route.to.calendar, &w)?;
    let mut tracked = store.tracked(&route.id)?;
    let mut changes = reconcile(
        route,
        &Audience::Unknown,
        &[],
        &destination,
        &tracked,
        &w,
        |_| Decision::unknown("Cleanup"),
    )?;
    for c in &changes {
        tracked.remove(&c.mirror.key);
    }
    for t in tracked.into_values() {
        changes.push(Change {
            action: Action::Remove,
            mirror: t.mirror,
            previous: Some(t.receipt),
            source_ref: None,
            status: "Remove route".into(),
        });
    }
    apply(store, route, &api, &changes)
}
