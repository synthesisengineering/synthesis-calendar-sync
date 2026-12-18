use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{
    Endpoint, Policy, Route,
    agenda::{self, Located},
    fingerprint, sample,
};
use calendar_sync_providers::{Provider, Span, Window};
use chrono::{Days, Local, NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn date_window(date: NaiveDate, days: u64) -> Result<Window> {
    date_window_in(date, days, &Local)
}

pub(crate) fn date_window_in<T: TimeZone>(date: NaiveDate, days: u64, zone: &T) -> Result<Window> {
    let until = date
        .checked_add_days(Days::new(days))
        .context("End date is out of range")?;
    let first = |d: NaiveDate| {
        (0..24)
            .find_map(|h| {
                zone.from_local_datetime(&d.and_hms_opt(h, 0, 0)?)
                    .earliest()
            })
            .map(|d| d.with_timezone(&Utc))
            .context("Date does not exist in your time zone")
    };
    Ok(Window {
        start: first(date)?,
        end: first(until)?,
    })
}
fn in_range(span: &Span, date: NaiveDate, days: u64, w: &Window) -> bool {
    match span {
        Span::Timed { start, end } => *start < w.end && *end > w.start,
        Span::AllDay { start, end } => *start < date + Days::new(days) && *end > date,
    }
}
pub fn read(store: &Store, date: NaiveDate, days: u64) -> Result<Value> {
    selected(store, date, days, None)
}
pub fn selected(
    store: &Store,
    date: NaiveDate,
    days: u64,
    allowed: Option<&BTreeMap<String, String>>,
) -> Result<Value> {
    view(store, date, days, allowed, None)
}
pub fn refresh(store: &Store, date: NaiveDate, days: u64) -> Result<Value> {
    use std::io::Read;
    let mut input = Vec::new();
    std::io::stdin().take(1_048_577).read_to_end(&mut input)?;
    ensure!(input.len() <= 1_048_576, "Refresh data too large.");
    let cursors: Value =
        serde_json::from_slice(&input).map_err(|_| anyhow::anyhow!("Invalid refresh data."))?;
    ensure!(cursors.is_object(), "Invalid refresh data.");
    view(store, date, days, None, Some(&cursors))
}
fn view(
    store: &Store,
    date: NaiveDate,
    days: u64,
    allowed: Option<&BTreeMap<String, String>>,
    cursors: Option<&Value>,
) -> Result<Value> {
    let mut next = json!({});
    let mut calendars = BTreeMap::new();
    let w = date_window(date, days)?;
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let mut owner_providers = BTreeMap::new();
    let mut controls = BTreeMap::new();
    let zone = iana_time_zone::get_timezone()
        .ok()
        .and_then(|s| s.parse::<chrono_tz::Tz>().ok());
    let native = allowed.is_none()
        && calendar_sync_providers::BUILD_MODE == calendar_sync_providers::BuildMode::Standard
        && !store.dir.join("paired-live").try_exists()?
        && crate::require_original_edit(store).is_ok();
    for account in store.accounts()? {
        if let Some(keys) = allowed
            && !keys
                .keys()
                .any(|ep| ep.split_once('/').is_some_and(|(a, _)| a == account.id))
        {
            continue;
        }
        let api = match Provider::open(&store.vault(&account)?) {
            Ok(v) => v,
            Err(e) => {
                errors.push(json!({"account":account.id,"error":e.to_string()}));
                continue;
            }
        };
        let available = match api.calendars() {
            Ok(v) => v,
            Err(e) => {
                errors.push(json!({"account":account.id,"error":e.to_string()}));
                continue;
            }
        };
        for cal in available {
            let ep = Endpoint {
                account: account.id.clone(),
                calendar: cal.id.clone(),
            };
            if allowed.is_some_and(|keys| !keys.contains_key(&ep.label())) {
                continue;
            }
            calendars.insert(ep.label(), format!("{} / {}", account.id, cal.name));
            let owner = if native && cal.writable && zone.is_some() {
                api.owner_calendar(&store.vault(&account)?, &cal.id).ok()
            } else {
                None
            };
            let result = if let (Some(owner), Some(zone)) = (owner, zone) {
                let result = match cursors {
                    Some(prior) => owner.refreshed_events(&w, zone, prior, &mut next),
                    None => owner.events(&w, zone),
                };
                result.map(|rows| {
                    owner_providers.insert(ep.label(), owner.capabilities());
                    rows.into_iter()
                        .map(|(e, details)| {
                            if !details.is_null() {
                                controls.insert(fingerprint(&[&ep.label(), &e.id]), details);
                            }
                            e
                        })
                        .collect()
                })
            } else {
                if allowed.is_none() {
                    let reason = if !cal.writable {
                        "The provider reports read-only access. Contact the calendar owner for changes."
                    } else if !native {
                        "This profile does not permit original event changes. Check account and coordination settings."
                    } else if zone.is_none() {
                        "Check the computer’s time zone and refresh the calendar."
                    } else {
                        match account.provider {
                            calendar_sync_providers::ProviderKind::Icloud => {
                                "Use Calendar for invitations and event changes. Eligible personal events support title edits here."
                            }
                            calendar_sync_providers::ProviderKind::Google => {
                                "Editing requires verified owner access to the connected primary Google calendar. Use the original for delegated calendars."
                            }
                            calendar_sync_providers::ProviderKind::Outlook => {
                                "Editing requires verified owner access to this Outlook calendar. Use Outlook for delegated calendars."
                            }
                        }
                    };
                    owner_providers
                        .insert(ep.label(), json!({"kind":account.provider,"reason":reason}));
                }
                api.events(&cal.id, &w)
            };
            let events = match result {
                Ok(v) => v,
                Err(e) => {
                    errors.push(json!({"calendar":ep.label(),"error":e.to_string()}));
                    continue;
                }
            };
            for event in events.into_iter().filter(|e| {
                !calendar_sync_core::safety::agenda_output(e) && in_range(&e.span, date, days, &w)
            }) {
                entries.push(Located {
                    endpoint: ep.clone(),
                    name: format!("{} / {}", account.id, cal.name),
                    writable: cal.writable
                        && (account.provider == calendar_sync_providers::ProviderKind::Icloud
                            || owner_providers
                                .get(&ep.label())
                                .is_some_and(|p| p["selection"].is_string())),
                    event,
                });
            }
        }
    }
    let routes = store.routes()?;
    // A current marker cannot overrule a contradictory receipt. An
    // externally modified destination stays visible for review.
    for route in &routes {
        let tracked = store.tracked(&route.id)?;
        if tracked.is_empty() {
            continue;
        }
        for entry in entries.iter_mut().filter(|x| x.endpoint == route.to) {
            if let Some(previous) = entry.event.mirror_key.as_ref().and_then(|k| tracked.get(k))
                && !calendar_sync_core::safety::exact(previous, &entry.event)
            {
                entry.event.evidence.altered = true;
            }
        }
    }
    let mut items = crate::migration::group(store, agenda::calendar(&entries, &routes))?;
    if crate::migration::observing(store)? {
        for item in &mut items {
            item.editable = false;
            item.open_url = None;
        }
    } else if crate::coordination::attached(store)? {
        for item in &mut items {
            item.editable = false;
        }
    }
    if allowed.is_some_and(|keys| keys.len() != calendars.len()) {
        errors.push(json!({"error":"An approved calendar is unavailable."}));
    }
    let mut rows = owner_rows(&entries, items, false)?;
    for row in &mut rows {
        decorate(row, &controls, &owner_providers);
    }
    let review_queue = if allowed.is_none() {
        crate::review::queue(store, &entries, &routes, &calendars, &errors, date, days)?
    } else {
        Value::Null
    };
    let mut page = json!({"days":days,"from":date,"timezone":"local","invented":false,"items":rows,"errors":errors,"calendars":calendars,
            "review_queue":review_queue,"owner_zone":zone.map(|z|z.name()).unwrap_or_default(),"owner_accounts":owner_providers.iter().filter_map(|(k,p)|p["selection"].is_string().then_some(k)).collect::<Vec<_>>(),"owner_providers":owner_providers});
    if cursors.is_some() && errors.is_empty() && next.to_string().len() < 1_000_000 {
        page["refresh_cursors"] = next;
    }
    Ok(page)
}
fn decorate(
    row: &mut Value,
    controls: &BTreeMap<String, Value>,
    providers: &BTreeMap<String, Value>,
) {
    if let Some(invites) = row.get_mut("invitations").and_then(Value::as_array_mut) {
        for invite in invites {
            decorate(invite, controls, providers);
        }
    }
    if row["endpoint"]
        .as_str()
        .is_some_and(|k| providers.get(k).is_some_and(|p| p["selection"].is_string()))
    {
        row["editable"] = json!(false);
        if row["standalone_copy"] == false
            && row["review"].is_null()
            && let Some(data) = row["id"]
                .as_str()
                .and_then(|k| controls.get(k))
                .and_then(Value::as_object)
        {
            for (k, v) in data {
                row[k] = v.clone();
            }
            row["evidence"] = json!("original");
        }
    }
}

pub fn invented(date: NaiveDate, days: u64) -> Result<Value> {
    let originals = sample::source_events("normal");
    let demo = sample::demo("normal", false)?;
    let mut entries = Vec::new();
    let mut routes = BTreeMap::new();
    for (name, event, _) in &originals {
        let ep = Endpoint::parse(name)?;
        entries.push(Located {
            endpoint: ep.clone(),
            name: name.to_string(),
            writable: false,
            event: event.clone(),
        });
        for row in demo["rows"].as_array().context("Sample rows missing")? {
            if row["source"] != *name {
                continue;
            }
            let to = Endpoint::parse(
                row["destination"]
                    .as_str()
                    .context("Invalid sample destination")?,
            )?;
            let route = Route::new(ep.clone(), to.clone(), Policy::default())?;
            if row["source_ref"] != route.source_ref(&event.id) {
                continue;
            }
            let route = routes.entry(route.id.clone()).or_insert(route);
            let key = route.mirror_key(&event.id);
            let mut block = event.clone();
            block.id = key.clone();
            block.remote_id = key.clone();
            block.title = row["title"]
                .as_str()
                .context("Missing sample title")?
                .to_owned();
            block.notes.clear();
            block.evidence = Default::default();
            block.free = false;
            block.declined = false;
            block.mirror_key = Some(key);
            entries.push(Located {
                endpoint: to.clone(),
                name: to.label(),
                writable: false,
                event: block,
            });
        }
    }
    let day = |d| NaiveDate::from_ymd_opt(2027, 3, d).unwrap();
    let hour = |d, h| Utc.with_ymd_and_hms(2027, 3, d, h, 0, 0).unwrap();
    for (id, title, span) in [
        (
            "fair",
            "Community print fair",
            Span::AllDay {
                start: day(15),
                end: day(16),
            },
        ),
        (
            "press",
            "Press check at the studio",
            Span::Timed {
                start: hour(17, 14),
                end: hour(17, 15),
            },
        ),
        (
            "workshop",
            "Volunteer map workshop",
            Span::Timed {
                start: hour(19, 17),
                end: hour(19, 18),
            },
        ),
    ] {
        let mut event = originals[0].1.clone();
        event.id = id.into();
        event.remote_id = id.into();
        event.title = title.into();
        event.notes.clear();
        event.span = span;
        entries.push(Located {
            endpoint: Endpoint::parse("icloud/home")?,
            name: "icloud/home".into(),
            writable: false,
            event,
        });
    }
    let w = date_window(date, days)?;
    entries.retain(|e| in_range(&e.event.span, date, days, &w));
    let items = agenda::calendar(&entries, &routes.into_values().collect::<Vec<_>>());
    Ok(
        json!({"from":date,"days":days,"timezone":"local","invented":true,"items":owner_rows(&entries,items,true)?,"errors":[]}),
    )
}
pub fn edit_title(
    store: &Store,
    endpoint: &str,
    id: &str,
    revision: &str,
    confirm: bool,
) -> Result<Value> {
    use std::io::Read;
    ensure!(confirm, "Confirm the original event title change");
    let mut value = String::new();
    std::io::stdin().take(8193).read_to_string(&mut value)?;
    let title = value.trim();
    ensure!(
        !title.is_empty() && title.chars().count() <= 512 && !title.chars().any(char::is_control),
        "Use a single-line event title up to 512 characters"
    );
    let ep = Endpoint::parse(endpoint)?;
    let _lock = store.lock()?;
    crate::require_original_edit(store)?;
    ensure!(
        !crate::migration::is_linked_destination(store, &ep, id)?,
        "This event is a confirmed availability copy. Open its original to edit."
    );
    let api = Provider::open(&store.provider_account(&ep.account)?)?;
    let receipt = api.edit_original(
        &ep.calendar,
        &calendar_sync_providers::Receipt {
            id: id.into(),
            etag: revision.into(),
        },
        title,
    )?;
    Ok(json!({"edited":true,"revision":receipt.etag}))
}

fn owner_rows(entries: &[Located], items: Vec<agenda::Item>, invented: bool) -> Result<Vec<Value>> {
    let facts: BTreeMap<_, _> = entries
        .iter()
        .map(|row| {
            (
                fingerprint(&[&row.endpoint.label(), &row.event.id]),
                &row.event,
            )
        })
        .collect();
    let observed = Utc::now().to_rfc3339();
    let mut groups: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    let mut rows = vec![];
    for item in items {
        let mut row = serde_json::to_value(&item)?;
        if let Some(event) = facts.get(&item.id) {
            let ev = &event.evidence;
            if !item.standalone_copy {
                row["response"] = json!(ev.response);
                if item.declined {
                    row["response"] = json!("declined");
                }
                row["evidence"] = json!(if ev.manual {
                    "confirmed_original"
                } else if ev.invitation {
                    "invitation"
                } else {
                    "calendar_entry"
                });
            }
            // Organizer, UID and exact occurrence boundaries must agree.
            // Never hide two invitations delivered to the same account.
            if ev.invitation
                && !ev.altered
                && !item.standalone_copy
                && item.review.is_none()
                && let (Some(uid), Some(organizer)) = (&event.ical_uid, &ev.organizer)
                && !uid.trim().is_empty()
                && !organizer.trim().is_empty()
            {
                let recurrence = serde_json::from_str::<[String; 2]>(&event.id).ok();
                let occurrence = recurrence.as_ref().map_or("", |pair| pair[1].as_str());
                let key = fingerprint(&[
                    uid,
                    organizer,
                    occurrence,
                    &item.start,
                    &item.end,
                    &item.title,
                ]);
                groups.entry(key).or_default().push(rows.len());
            }
        }
        for copy in row["copies"]
            .as_array_mut()
            .context("Missing destination evidence")?
        {
            if let Some(ev) = copy["id"].as_str().and_then(|id| facts.get(id)) {
                copy["busy"] = json!(!ev.free && !ev.declined);
                copy["creator"] = json!(ev.evidence.creator);
                copy["organizer"] = json!(ev.evidence.organizer);
                copy["evidence"] = json!(if ev.mirror_key.is_some() {
                    "occurrence_marker"
                } else {
                    "owner_link"
                });
                copy["privacy"] = json!(if invented { "private" } else { "unknown" });
                copy["verified"] = json!(!invented);
                copy["checked_at"] = json!(observed);
            }
        }
        rows.push(row);
    }
    let mut folded = std::collections::BTreeSet::new();
    for indices in groups.values().filter(|x| x.len() > 1) {
        let accounts: std::collections::BTreeSet<_> = indices
            .iter()
            .filter_map(|&i| rows[i]["endpoint"].as_str()?.split_once('/').map(|p| p.0))
            .collect();
        if accounts.len() != indices.len() {
            continue;
        }
        let first = indices
            .iter()
            .copied()
            .find(|&i| rows[i]["declined"] != true)
            .unwrap_or(indices[0]);
        let mut invitations = vec![];
        for &i in indices {
            if i == first {
                continue;
            }
            folded.insert(i);
            invitations.push(rows[i].take());
        }
        rows[first]["invitations"] = json!(invitations);
    }
    Ok(rows
        .into_iter()
        .enumerate()
        .filter_map(|(i, row)| (!folded.contains(&i)).then_some(row))
        .collect())
}

pub fn example_day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2027, 3, 16).unwrap()
}

/// An offline walkthrough. Each Busy block goes through the normal marker
/// check. Two originals share coverage while remaining two commitments.
pub fn story(date: NaiveDate, days: u64) -> Result<Value> {
    let window = date_window(date, days)?;
    let mut entries = vec![];
    let mut routes = BTreeMap::new();
    let names = ["Personal", "Work", "Advisory"];
    let calendars = ["personal/main", "work/main", "advisory/main"];
    let tick = |minutes: i64| {
        Utc.with_ymd_and_hms(2027, 3, 16, 4, 0, 0).unwrap() + chrono::Duration::minutes(minutes)
    };
    let span = |a, b| Span::Timed {
        start: tick(a),
        end: tick(b),
    };
    let mut seed = sample::source_events("normal").remove(0).1;
    seed.notes.clear();
    for (i, (a, b, title, source, mirrors)) in [
        (540, 570, "Family appointment", 0, vec![(1, 570), (2, 570)]),
        (600, 660, "Deep work", 1, vec![(0, 660), (2, 660)]),
        (660, 690, "Hold", 1, vec![]),
        (780, 840, "Board call", 2, vec![(0, 810), (1, 840)]),
        (810, 840, "Project meeting", 0, vec![]),
    ]
    .into_iter()
    .enumerate()
    {
        let mut event = seed.clone();
        event.id = format!("example-{i}");
        event.remote_id = event.id.clone();
        event.span = span(a, b);
        event.title = title.into();
        event.evidence = Default::default();
        event.evidence.manual = true;
        let ep = Endpoint::parse(calendars[source])?;
        entries.push(Located {
            endpoint: ep.clone(),
            name: names[source].into(),
            writable: false,
            event: event.clone(),
        });
        for (dest, end) in mirrors {
            let to = Endpoint::parse(calendars[dest])?;
            let route = Route::new(ep.clone(), to.clone(), Policy::default())?;
            let route = routes.entry(route.id.clone()).or_insert(route);
            let mut block = seed.clone();
            block.id = route.mirror_key(&event.id);
            block.remote_id = block.id.clone();
            block.mirror_key = Some(block.id.clone());
            block.title = "Busy".into();
            block.span = span(a, end);
            block.evidence = Default::default();
            block.evidence.creator = Some(names[dest].into());
            block.evidence.organizer = Some(names[dest].into());
            entries.push(Located {
                endpoint: to,
                name: names[dest].into(),
                writable: false,
                event: block,
            });
        }
    }
    entries.retain(|e| in_range(&e.event.span, date, days, &window));
    let items = agenda::calendar(&entries, &routes.into_values().collect::<Vec<_>>());
    let mut rows = owner_rows(&entries, items, true)?;
    let mut shared = None;
    for r in &mut rows {
        if r["title"] == "Board call" {
            for c in r["copies"].as_array_mut().unwrap() {
                if c["calendar"] == "Work" {
                    c["coverage"] =
                        json!("Also protects the project meeting from 1:30 p.m. Eastern.");
                    shared = Some(c.clone());
                } else {
                    c["coverage"] = json!("A meeting already covers the second half hour.");
                }
            }
        }
    }
    if let Some(mut copy) = shared
        && let Some(row) = rows.iter_mut().find(|x| x["title"] == "Project meeting")
    {
        copy["coverage"] = json!("Shared coverage. No second block was needed.");
        row["copies"] = json!([copy]);
    }
    let mut data = json!({"from":date,"days":days,"timezone":"local","invented":true,"items":rows,"errors":[]});
    data["projection"] = crate::my_agenda::example(&data, date, days)?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_controls_require_a_verified_calendar_and_never_attach_to_copies() {
        let mut providers = BTreeMap::from([(
            "account/main".into(),
            json!({"kind":"google","reason":"Read only."}),
        )]);
        let controls = BTreeMap::from([(
            "event".into(),
            json!({"details":{"control":{"kind":"edit"}}}),
        )]);
        let mut row = json!({"id":"event","endpoint":"account/main","standalone_copy":false});
        decorate(&mut row, &controls, &providers);
        assert!(row["details"].is_null());
        providers.insert(
            "account/main".into(),
            json!({"kind":"google","selection":"verified"}),
        );
        row["standalone_copy"] = json!(true);
        decorate(&mut row, &controls, &providers);
        assert!(row["details"].is_null());
        row["standalone_copy"] = json!(false);
        row["review"] = json!("Unconfirmed");
        decorate(&mut row, &controls, &providers);
        assert!(row["details"].is_null());
        row["review"] = Value::Null;
        decorate(&mut row, &controls, &providers);
        assert_eq!(row["details"]["control"]["kind"], "edit");
        assert_eq!(row["evidence"], "original");
    }
    #[test]
    fn cross_account_invite_keeps_both_responses_and_uncertain_entries_separate() -> Result<()> {
        let mut event = sample::source_events("normal").remove(0).1;
        event.evidence.invitation = true;
        event.evidence.organizer = Some("host@example.invalid".into());
        event.evidence.response = Some("tentative".into());
        event.ical_uid = Some("appointment-1".into());
        let mut rows = vec![];
        for a in ["one", "two", "three"] {
            if a == "two" {
                event.evidence.response = Some("accepted".into());
            }
            if a == "three" {
                event.evidence.organizer = None;
            }
            rows.push(Located {
                endpoint: Endpoint::parse(&format!("{a}/main"))?,
                name: a.into(),
                writable: false,
                event: event.clone(),
            });
        }
        let result = owner_rows(&rows, agenda::calendar(&rows, &[]), true)?;
        assert_eq!(result.len(), 2);
        let both = result.iter().find(|r| r["invitations"].is_array()).unwrap();
        assert_eq!(both["invitations"].as_array().unwrap().len(), 1);
        assert_ne!(both["response"], both["invitations"][0]["response"]);
        Ok(())
    }
}
