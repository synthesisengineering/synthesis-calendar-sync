//! Owner decisions for an independent desktop. Read-only calendar evidence in,
//! one versioned classification out. Only the ordinary route planner can write.
pub(crate) mod managed;
use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{
    Endpoint, Route,
    agenda::Located,
    fingerprint,
    safety::{Origin, gaps, occupied, origin},
};
use calendar_sync_providers::{BUILD_MODE, BuildMode, Event, Span};
use chrono::{NaiveDate, Utc};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read};

pub(crate) fn available(s: &Store) -> Result<bool> {
    Ok(BUILD_MODE == BuildMode::Standard
        && !s.dir.join("paired-live").try_exists()?
        && !crate::migration::observing(s)?
        && !crate::coordination::attached(s)?)
}

fn routes_for<'a>(routes: &'a [Route], ep: &Endpoint, e: &Event) -> Vec<&'a Route> {
    routes
        .iter()
        .filter(|r| r.from == *ep && r.enabled && !r.excluded.contains(&r.source_ref(&e.id)))
        .collect()
}

fn eligible(e: &Event) -> bool {
    if !occupied(e)
        || e.evidence.altered
        || origin(e) != Origin::Ambiguous
        || e.etag.as_deref().is_none_or(str::is_empty)
        || !matches!(e.span, Span::Timed { .. })
        || crate::migration::is_notion_block(e)
    {
        return false;
    }
    // Even a human decision cannot turn an identified output into an input.
    let mut check = e.clone();
    check.evidence.manual = true;
    origin(&check) == Origin::Original
}

fn key(ep: &Endpoint, e: &Event, routes: &[&Route]) -> Result<String> {
    let payload = serde_json::to_string(&(
        ep,
        &e.id,
        &e.remote_id,
        &e.etag,
        &e.span,
        &e.title,
        &e.notes,
        &e.evidence,
        routes,
    ))?;
    Ok(fingerprint(&["review-v1", &payload]))
}
fn prior(s: &Store, key: &str) -> Result<Option<String>> {
    Ok(s.db()
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [format!("review-v1:{key}")],
            |r| r.get(0),
        )
        .optional()?)
}
fn revision(s: &Store, case: &str) -> Result<i64> {
    Ok(s.db()
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM settings WHERE key=?1",
            [format!("review-seq:{case}")],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}
fn allowed(routes: &[&Route]) -> bool {
    !routes.is_empty()
        && routes
            .iter()
            .all(|r| r.protected() && r.approved.is_some() && !r.policy.guidance)
}

pub fn annotate(s: &Store, ep: &Endpoint, events: &mut [Event]) -> Result<()> {
    if !available(s)? {
        return Ok(());
    }
    let routes = s.routes()?;
    for r in routes.iter().filter(|r| r.to == *ep) {
        let receipts = s.tracked(&r.id)?;
        for e in events.iter_mut().filter(|e| e.mirror_key.is_none()) {
            if receipts.values().any(|t| t.receipt.id == e.remote_id) {
                // A stripped marker never makes a former output into an input.
                e.mirror_key = Some("unverified-former-output".into());
            }
        }
    }
    for e in events.iter_mut().filter(|e| eligible(e)) {
        let targets = routes_for(&routes, ep, e);
        if allowed(&targets) && prior(s, &key(ep, e, &targets)?)?.as_deref() == Some("original") {
            e.evidence.manual = true;
        }
    }
    Ok(())
}

pub(crate) fn intentionally_local(
    s: &Store,
    routes: &[Route],
    ep: &Endpoint,
    e: &Event,
) -> Result<bool> {
    if !eligible(e) {
        return Ok(false);
    }
    let targets = routes_for(routes, ep, e);
    Ok(allowed(&targets)
        && matches!(
            prior(s, &key(ep, e, &targets)?)?.as_deref(),
            Some("copy" | "local")
        ))
}

fn minutes(pieces: &[Span]) -> i64 {
    pieces
        .iter()
        .map(|p| {
            let w = p.window();
            (w.end - w.start).num_seconds()
        })
        .sum::<i64>()
        .saturating_add(59)
        / 60
}

pub fn queue(
    s: &Store,
    entries: &[Located],
    routes: &[Route],
    names: &BTreeMap<String, String>,
    errors: &[Value],
    date: NaiveDate,
    days: u64,
) -> Result<Value> {
    if !available(s)? {
        return Ok(Value::Null);
    }
    let now = Utc::now();
    let page = crate::agenda::date_window(date, days)?;
    let mut items = Vec::new();
    for x in entries.iter().filter(|x| eligible(&x.event)) {
        let e = &x.event;
        let w = e.span.window();
        let targets = routes_for(routes, &x.endpoint, e);
        if targets.is_empty() || w.end <= now {
            continue;
        }
        let id = fingerprint(&[&x.endpoint.label(), &e.id]);
        let case = key(&x.endpoint, e, &targets)?;
        let previous = prior(s, &case)?;
        let serial = revision(s, &case)?;
        let mut destinations = Vec::new();
        let mut total = 0i64;
        let mut unique = Vec::new();
        let mut evidence = Vec::new();
        let mut blocked = if !errors.is_empty() || w.start < page.start || w.end > page.end {
            Some("Refresh the entire interval and reconnect any missing calendar before deciding.")
        } else if !allowed(&targets) {
            Some("Review the direction and its privacy settings before protecting this time.")
        } else {
            None
        };
        for r in &targets {
            let Some(name) = names.get(&r.to.label()) else {
                blocked = Some("A destination is unavailable. Reconnect it and refresh.");
                continue;
            };
            let mut covered = Vec::new();
            for v in entries
                .iter()
                .filter(|v| v.endpoint == r.to && v.event.span.overlaps(&e.span))
            {
                evidence.push(fingerprint(&[&r.id, &serde_json::to_string(&v.event)?]));
                if occupied(&v.event) {
                    covered.push(v.event.span.clone())
                }
            }
            let Ok(open) = gaps(&e.span, &covered) else {
                blocked = Some("An all-day overlap needs a calendar comparison before deciding.");
                continue;
            };
            let mut intervals = Vec::new();
            for p in &open {
                let part = p.window();
                intervals.push([part.start, part.end]);
                let rest = gaps(p, &unique)?;
                unique.extend(rest);
            }
            let n = minutes(&open);
            total += n;
            destinations.push(
                json!({"calendar":name,"route":r.id,"destination":fingerprint(&[&r.to.label()]),"minutes":n,"intervals":intervals,"visibility":"Private"}),
            );
        }
        evidence.sort();
        let mut proofs = json!({});
        if blocked.is_none() {
            let snapshot = serde_json::to_string(&(
                &case,
                serial,
                &previous,
                &destinations,
                &evidence,
                date,
                days,
            ))?;
            for action in ["original", "local", "copy", "undo"] {
                if (action == "undo" && previous.is_none()) || previous.as_deref() == Some(action) {
                    continue;
                }
                proofs[action] = json!(fingerprint(&["choice-v1", &snapshot, action]));
            }
        }
        items.push(json!({"kind":"hold","id":id,"start":w.start,"end":w.end,"title":e.title,"calendar":x.name,
            "creator":e.evidence.creator,"organizer":e.evidence.organizer,"attending":e.evidence.response,
            "decision":previous,"gap_minutes":total,"unique_minutes":minutes(&unique),
            "destinations":destinations,"blocked":blocked,"proofs":proofs,"issued":now.timestamp(),
            "case":case,"serial":serial,"standalone":true,"from":date,"days":days}));
    }
    let mut verified = Vec::new();
    for route in routes.iter().filter(|r| r.enabled) {
        let src = names.get(&route.from.label());
        let dst = names.get(&route.to.label());
        let rows = |ep: &Endpoint| {
            entries
                .iter()
                .filter(|v| v.endpoint == *ep)
                .map(|v| v.event.clone())
                .collect::<Vec<_>>()
        };
        let mut source = rows(&route.from);
        annotate(s, &route.from, &mut source)?;
        let dest = rows(&route.to);
        let plan = managed::inspect(
            s,
            route,
            &source,
            &dest,
            &page,
            errors.is_empty() && src.is_some() && dst.is_some(),
            now,
            |t| managed::absence(s, route, t),
        )?;
        for mut row in plan.items {
            row["from"] = json!(date);
            row["days"] = json!(days);
            row["calendar"] = json!(dst);
            row["source_calendar"] = json!(src);
            row["survivor_calendar"] = json!(src);
            row["destinations"][0]["calendar"] = json!(dst);
            row["destinations"][0]["route"] = json!(route.id);
            row["destinations"][0]["destination"] = json!(fingerprint(&[&route.to.label()]));
            if row["kind"] == "duplicate" {
                row["verify"] = json!([row["case"]]);
            }
            items.retain(|v| v["id"] != row["id"]);
            items.push(row);
        }
        if errors.is_empty() {
            for t in s.tracked(&route.id)?.values() {
                if dest
                    .iter()
                    .filter(|e| calendar_sync_core::safety::exact(t, e))
                    .count()
                    == 1
                {
                    let proof = managed::survivor_key(route, t)?;
                    if let Some(case) = s
                        .db()
                        .query_row("SELECT value FROM settings WHERE key=?1", [proof], |r| {
                            r.get::<_, String>(0)
                        })
                        .optional()?
                    {
                        verified.push(case);
                    }
                }
            }
        }
    }
    let failures = if errors.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "{} incomplete calendar reads. Reconnect affected accounts and refresh before deciding.",
            errors.len()
        )]
    };
    Ok(json!({"checked_at":now,"items":items,"verified":verified,"errors":failures}))
}

pub fn resolve(s: &Store) -> Result<Value> {
    let request: Value = serde_json::from_reader(std::io::stdin().take(16385))?;
    let date: NaiveDate = serde_json::from_value(request["from"].clone())?;
    let days = request["days"].as_u64().context("Refresh the calendar")?;
    ensure!(
        (1..=60).contains(&days) && available(s)?,
        "Review is unavailable for this profile"
    );
    let routes = serde_json::to_vec(&s.routes()?)?;
    let page = crate::agenda::read(s, date, days)?;
    let _lease = s.lock()?;
    ensure!(
        available(s)? && routes == serde_json::to_vec(&s.routes()?)?,
        "Directions changed. Review again."
    );
    save(s, &request, &page["review_queue"])
}

fn save(s: &Store, p: &Value, queue: &Value) -> Result<Value> {
    let tx = s.db().unchecked_transaction()?;
    let result = if let Some(selected) = p.get("selected") {
        let rows = selected.as_array().context("Choose reservations again")?;
        ensure!(
            (2..=12).contains(&rows.len())
                && p["standalone"] == true
                && matches!(p["decision"].as_str(), Some("original" | "local" | "copy")),
            "Select reservations with one common action"
        );
        let mut replies = vec![];
        for member in rows {
            ensure!(
                ["issued", "decision", "from", "days"]
                    .iter()
                    .all(|k| member[k] == p[k])
                    && queue["items"].as_array().is_some_and(|v| v
                        .iter()
                        .any(|r| r["id"] == member["id"]
                            && r["kind"] == "hold"
                            && r["decision"].is_null())),
                "Review each selected occurrence again"
            );
            replies.push(save_one(s, member, queue)?);
        }
        json!({"standalone":true,"selected":replies,"submitted_at":Utc::now().timestamp()})
    } else {
        save_one(s, p, queue)?
    };
    tx.commit()?;
    Ok(result)
}

fn save_one(s: &Store, p: &Value, queue: &Value) -> Result<Value> {
    let now = Utc::now().timestamp();
    let issued = p["issued"].as_i64().context("Missing review time")?;
    let action = p["decision"].as_str().context("Missing decision")?;
    ensure!(
        p["standalone"] == true
            && (now - 180..=now).contains(&issued)
            && matches!(
                action,
                "original"
                    | "local"
                    | "copy"
                    | "undo"
                    | "independent"
                    | "replace"
                    | "retire"
                    | "restore"
                    | "suppress"
            ),
        "Refresh the case and choose again."
    );
    let mut matches = queue["items"]
        .as_array()
        .context("Refresh review")?
        .iter()
        .filter(|r| r["id"] == p["id"]);
    let row = matches
        .next()
        .context("This case changed. Review it again.")?;
    let case = row["case"].as_str().context("Unknown case")?;
    let seq = revision(s, case)?;
    ensure!(
        row["serial"] == seq
            && matches.next().is_none()
            && p["case"] == case
            && p["proof"].is_string()
            && row["proofs"][action] == p["proof"]
            && json!(prior(s, case)?) == row["decision"],
        "This case changed. Compare the latest calendars before confirming."
    );
    s.db().execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",rusqlite::params![format!("review-seq:{case}"),seq.checked_add(1).context("Refresh review")?])?;
    let setting = format!("review-v1:{case}");
    if action == "retire" {
        let marker = row["retirement"]
            .as_str()
            .context("Compare the surviving block")?;
        s.db().execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
            [marker, case],
        )?;
    }
    if action == "undo" {
        s.db()
            .execute("DELETE FROM settings WHERE key=?1", [&setting])?;
    } else {
        s.db().execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[&setting,action])?;
    }
    Ok(
        json!({"id":row["id"],"case":case,"decision":action,"standalone":true,"submitted_at":now,"verify":row["verify"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    fn input(row: &Value, choice: &str) -> Value {
        json!({"standalone":true,"case":row["case"],"id":row["id"],"proof":row["proofs"][choice],"issued":row["issued"],"decision":choice})
    }
    #[test]
    fn one_decision_two_destinations_partial_coverage_replay_and_undo() -> Result<()> {
        if BUILD_MODE != BuildMode::Standard {
            return Ok(());
        }
        let tmp = tempfile::tempdir()?;
        let db = Store::open(tmp.path())?;
        let ep = |name: &str| Endpoint {
            account: name.to_owned(),
            calendar: "primary".into(),
        };
        let mut names = BTreeMap::new();
        let src = ep("home");
        let x = Utc::now() + Duration::days(2);
        let date = (x - Duration::days(1)).date_naive();
        let mut event = calendar_sync_core::sample::source_events("normal")
            .remove(0)
            .1;
        event.title = "Hold".into();
        event.evidence = Default::default();
        event.notes.clear();
        event.etag = Some("r1".into());
        event.span = Span::Timed {
            start: x,
            end: x + Duration::minutes(30),
        };
        let mut list = vec![Located {
            endpoint: src.clone(),
            name: "Private".into(),
            writable: true,
            event: event.clone(),
        }];
        for name in ["studio", "club"] {
            let mut r = Route::new(src.clone(), ep(name), Default::default())?;
            r.approved = Some("readback".into());
            r.enabled = true;
            names.insert(r.to.label(), name.to_owned());
            db.save_route(&r)?;
        }
        let mut cover = event.clone();
        cover.id = "unrelated".into();
        cover.span = Span::Timed {
            start: x,
            end: x + Duration::minutes(15),
        };
        list.push(Located {
            endpoint: ep("studio"),
            name: "Studio".into(),
            writable: true,
            event: cover,
        });
        let read = |l: &[Located]| queue(&db, l, &db.routes()?, &names, &[], date, 3);
        assert!(read(&list)?.is_null());
        crate::migration::set_observing(&db, false)?;
        let q = read(&list)?;
        let row = &q["items"][0];
        assert_eq!(row["unique_minutes"], 30);
        assert_eq!(row["gap_minutes"], 45);
        let ask = input(row, "original");
        let mut late = ask.clone();
        late["issued"] = json!(Utc::now().timestamp() - 181);
        assert!(save(&db, &late, &q).is_err());
        list[1].event.etag = Some("updated".into());
        assert!(save(&db, &ask, &read(&list)?).is_err());
        list[1].event.etag = Some("r1".into());
        save(&db, &ask, &read(&list)?)?;
        assert!(save(&db, &ask, &q).is_err());
        let mut records = vec![event.clone()];
        annotate(&db, &src, &mut records)?;
        assert_eq!(origin(&records[0]), Origin::Original);
        let mut changed = vec![event.clone()];
        changed[0].etag = Some("r2".into());
        annotate(&db, &src, &mut changed)?;
        assert_eq!(origin(&changed[0]), Origin::Ambiguous);
        let q = read(&list)?;
        save(&db, &input(&q["items"][0], "undo"), &q)?;
        let q = read(&list)?;
        assert!(save(&db, &ask, &q).is_err());
        save(&db, &input(&q["items"][0], "copy"), &q)?;
        let mut output = vec![event.clone()];
        annotate(&db, &src, &mut output)?;
        assert_eq!(event, output[0]);
        let mut selections = Vec::new();
        for number in 0..3 {
            let mut member = Located {
                endpoint: src.clone(),
                name: "Private".into(),
                writable: true,
                event: event.clone(),
            };
            member.event.id = format!("member-{number}");
            selections.push(member);
        }
        let group = read(&selections)?;
        let first = input(&group["items"][0], "local");
        let third = input(&group["items"][2], "local");
        let request = json!({"selected":[first,third],"decision":"local","issued":first["issued"],"standalone":true});
        selections[2].event.etag = Some("revised".into());
        assert!(save(&db, &request, &read(&selections)?).is_err());
        assert!(read(&selections)?["items"][0]["decision"].is_null());
        selections[2].event.etag = Some("r1".into());
        assert_eq!(
            save(&db, &request, &read(&selections)?)?["selected"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let result = read(&selections)?;
        assert_eq!(result["items"][0]["decision"], "local");
        assert!(result["items"][1]["decision"].is_null());
        assert_eq!(result["items"][2]["decision"], "local");
        assert!(intentionally_local(
            &db,
            &db.routes()?,
            &src,
            &selections[0].event
        )?);
        assert!(!intentionally_local(
            &db,
            &db.routes()?,
            &src,
            &selections[1].event
        )?);
        let incomplete = queue(
            &db,
            &selections,
            &db.routes()?,
            &names,
            &[json!({"account":"omitted"})],
            date,
            3,
        )?;
        assert_eq!(incomplete["errors"].as_array().unwrap().len(), 1);
        assert!(incomplete["items"][1]["proofs"]["original"].is_null());
        list[0].event.notes = "Blocked by Notion".into();
        assert!(read(&list)?["items"].as_array().unwrap().is_empty());
        list[0].event.notes.clear();
        list[0].event.mirror_key = Some("opaque".into());
        assert!(read(&list)?["items"].as_array().unwrap().is_empty());
        Ok(())
    }
}
