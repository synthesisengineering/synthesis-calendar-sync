//! Derive the same review cases for the local agenda and the single writer.
//! The journal keeps the old receipts, including any frozen provider objects.
use super::*;
use calendar_sync_core::{
    Action, Change, Tracked,
    safety::{MAX_FRAGMENTS, ReviewHolds, exact},
};
use calendar_sync_providers::{Provider, Window};

#[derive(Default)]
pub(crate) struct Managed {
    pub holds: ReviewHolds,
    pub retire: Vec<Change>,
    pub items: Vec<Value>,
}

pub(crate) fn absence(store: &Store, route: &Route, tracked: &Tracked) -> bool {
    let verify = || -> Result<bool> {
        let api = Provider::open(&store.provider_account(&route.to.account)?)?;
        let id = &route.to.calendar;
        let key = &tracked.mirror.key;
        Ok(api.lookup_owned(id, key, Some(&tracked.receipt))?.is_none()
            && api.lookup_owned(id, key, None)?.is_none())
    };
    verify().unwrap_or(false)
}

// Both paths are allowed to make use of a *negative* result only after two
// independent lookups. A failed or partial page never constitutes a deletion.
#[allow(clippy::too_many_arguments)]
pub(crate) fn inspect(
    s: &Store,
    r: &Route,
    source: &[Event],
    dest: &[Event],
    page: &Window,
    complete: bool,
    now: chrono::DateTime<Utc>,
    absent: impl Fn(&Tracked) -> bool,
) -> Result<Managed> {
    let mut result = Managed::default();
    let tracked = s.tracked(&r.id)?;
    if tracked.is_empty() {
        return Ok(result);
    }
    let expected: BTreeMap<_, _> = source
        .iter()
        .filter(|e| {
            occupied(e)
                && origin(e) == Origin::Original
                && !r.excluded.contains(&r.source_ref(&e.id))
                && !crate::migration::is_notion_block(e)
        })
        .flat_map(|e| (0..MAX_FRAGMENTS).map(move |i| (r.fragment_key(&e.id, i), e)))
        .collect();
    let mut matching = BTreeMap::new();
    let mut conflicts = Vec::new();
    for (key, t) in &tracked {
        let w = t.mirror.span.window();
        if w.end <= now || w.start >= page.end || w.end <= page.start {
            continue;
        }
        let rows: Vec<_> = dest
            .iter()
            .filter(|e| e.remote_id == t.receipt.id || e.mirror_key.as_ref() == Some(key))
            .collect();
        match rows.as_slice() {
            [event] if exact(t, event) && event.notes.is_empty() => {
                matching
                    .entry((w.start, w.end))
                    .or_insert_with(Vec::new)
                    .push((t, *event));
            }
            _ => conflicts.push((t, rows)),
        }
    }
    let mut cases = Vec::new();
    for (tracked, rows) in conflicts {
        let missing = rows.is_empty();
        let valid = if missing {
            complete && absent(tracked)
        } else {
            rows.len() == 1
                && rows[0].remote_id == tracked.receipt.id
                && rows[0].mirror_key.as_ref() == Some(&tracked.mirror.key)
                && rows[0].etag.as_deref().is_some_and(|s| !s.is_empty())
        };
        cases.push((tracked, rows.first().copied(), None, valid));
    }
    for group in matching.values_mut().filter(|v| v.len() > 1) {
        // Keep the earliest fragment key so the ordinary projection continues
        // to select the very same object on all subsequent passes.
        group.sort_by_key(|(t, _)| {
            expected
                .get(&t.mirror.key)
                .and_then(|e| {
                    (0..MAX_FRAGMENTS).find(|i| r.fragment_key(&e.id, *i) == t.mirror.key)
                })
                .unwrap_or(MAX_FRAGMENTS)
        });
        let (keep, survivor) = group[0];
        let pair = group.len() == 2
            && group[1].0.receipt.id != keep.receipt.id
            && dest
                .iter()
                .filter(|e| occupied(e) && e.span.overlaps(&keep.mirror.span))
                .count()
                == 2;
        for (t, e) in &group[1..] {
            cases.push((*t, Some(*e), Some((keep, survivor)), pair));
        }
    }
    for (t, current, survivor, valid) in cases {
        let key = &t.mirror.key;
        let w = t.mirror.span.window();
        let original = expected.get(key).copied();
        let eligible = |e: &&Event| {
            e.etag.as_deref().is_some_and(|v| !v.is_empty())
                && gaps(&t.mirror.span, std::slice::from_ref(&e.span)).is_ok_and(|v| v.is_empty())
        };
        let contributor = original.filter(eligible);
        let retained = survivor
            .and_then(|(other, _)| expected.get(&other.mirror.key).copied())
            .filter(eligible);
        let duplicate = survivor.is_some();
        let kind = if duplicate {
            "duplicate"
        } else if current.is_some() {
            "changed"
        } else {
            "missing"
        };
        let complete = complete
            && allowed(&[r])
            && w.start >= page.start
            && w.end <= page.end
            && w.start > now
            && matches!(t.mirror.span, Span::Timed { .. })
            && contributor.is_some()
            && valid
            && (!duplicate || retained.is_some());
        let mut coverage = Vec::new();
        let mut evidence = Vec::new();
        for e in dest.iter().filter(|e| e.span.overlaps(&t.mirror.span)) {
            if occupied(e) {
                coverage.push(e.span.clone());
            }
            // New verified replacement fragments may cover the gap on a later
            // pass. A change to any external coverage reopens the case.
            if e.mirror_key
                .as_ref()
                .and_then(|k| tracked.get(k))
                .is_some_and(|v| exact(v, e))
            {
                continue;
            }
            evidence.push((&e.remote_id, &e.etag, e.free, e.declined));
        }
        evidence.sort();
        let open = gaps(&t.mirror.span, &coverage);
        let complete = complete && open.is_ok();
        let gaps = open.unwrap_or_default();
        let minutes = minutes(&gaps);
        let intervals: Vec<_> = gaps
            .iter()
            .map(|v| {
                let p = v.window();
                [p.start, p.end]
            })
            .collect();
        fn version(event: &Event) -> (&String, &Option<String>, &Span) {
            (&event.id, &event.etag, &event.span)
        }
        let evidence = serde_json::to_string(&(
            kind,
            r,
            t,
            original.map(version),
            current.map(version),
            survivor.map(|(other, _)| other),
            retained.map(version),
            &evidence,
        ))?;
        let case = fingerprint(&["managed-review-v1", &evidence]);
        let prior = prior(s, &case)?;
        let serial = revision(s, &case)?;
        let mut allowed_actions = vec![if kind == "missing" {
            "suppress"
        } else {
            "independent"
        }];
        if duplicate {
            allowed_actions.push("retire");
        } else if minutes > 0 {
            allowed_actions.push(if kind == "missing" {
                "restore"
            } else {
                "replace"
            });
        }
        if prior.is_some() {
            allowed_actions.push("undo");
        }
        let mut proofs = json!({});
        if complete {
            for choice in allowed_actions {
                if prior.as_deref() == Some(choice) {
                    continue;
                }
                let payload = serde_json::to_string(&(&case, &prior, serial, &intervals, choice))?;
                proofs[choice] = json!(fingerprint(&["managed-choice-v1", &payload]));
            }
        }
        let id = current
            .map(|e| fingerprint(&[&r.to.label(), &e.id]))
            .unwrap_or_else(|| case.clone());
        let display_id = |v: &Tracked| fingerprint(&[&v.receipt.id])[..8].to_string();
        let resolved = complete
            && prior
                .as_ref()
                .is_some_and(|a| matches!(a.as_str(), "replace" | "restore"));
        result.holds.frozen.insert(key.clone());
        if let Some((keep, _)) = survivor {
            result.holds.frozen.insert(keep.mirror.key.clone());
            if complete && prior.as_deref() == Some("retire") {
                result.retire.push(Change {
                    action: Action::Remove,
                    mirror: t.mirror.clone(),
                    previous: Some(t.receipt.clone()),
                    source_ref: None,
                    status: "Confirmed redundant block".into(),
                });
            }
        } else if !resolved
            && !gaps.is_empty()
            && let Some(e) = original
        {
            result
                .holds
                .exceptions
                .entry(e.id.clone())
                .or_default()
                .push(t.mirror.span.clone());
        }
        let reason = match kind {
            "duplicate" => "Two owned Busy blocks cover this same interval.",
            "missing" => "The saved block was not found in this interval.",
            _ => {
                "This entry differs from its saved revision. Its current version will stay untouched."
            }
        };
        result.items.push(json!({"id":id,"kind":kind,"retirement":format!("review-removal:{}",fingerprint(&[&r.id,key])),"title":match kind{
            "duplicate"=>"Two matching Busy blocks","changed"=>"Changed Busy block",_=>"Missing Busy block"},
            "reason":reason,"case":case,"serial":serial,"proofs":proofs,"decision":prior,"issued":now.timestamp(),
            "standalone":true,"start":w.start,"end":w.end,"gap_minutes":minutes,"unique_minutes":minutes,
            "source_title":original.map(|e|&e.title),"candidate":display_id(t),"survivor":survivor.map(|(v,_)|display_id(v)),
            "survivor_title":retained.map(|v|&v.title),"removal_verified":complete && duplicate,
            "current_start":current.map(|e|e.span.window().start),"current_end":current.map(|e|e.span.window().end),
            "creator":current.and_then(|e|e.evidence.creator.as_ref()),"organizer":current.and_then(|e|e.evidence.organizer.as_ref()),
            "blocked":(!complete).then_some("Refresh both calendars and verify the original, receipt and coverage. Both records stay intact."),
            "destinations":[{"minutes":minutes,"intervals":intervals,"visibility":"Private","title":"Busy"}]}));
    }
    Ok(result)
}

pub(crate) fn survivor_key(route: &Route, t: &Tracked) -> Result<String> {
    Ok(format!(
        "review-survivor:{}",
        fingerprint(&[&route.id, &serde_json::to_string(t)?])
    ))
}

pub(crate) fn retirement_authorized(s: &Store, route: &Route, key: &str) -> Result<String> {
    let marker = format!("review-removal:{}", fingerprint(&[&route.id, key]));
    let case: String =
        s.db()
            .query_row("SELECT value FROM settings WHERE key=?1", [&marker], |r| {
                r.get(0)
            })?;
    ensure!(
        prior(s, &case)?.as_deref() == Some("retire"),
        "Confirm removal of this exact receipt first"
    );
    Ok(marker)
}

pub(crate) fn record_survivor(s: &Store, route: &Route, key: &str, keep: &Tracked) -> Result<()> {
    let marker = retirement_authorized(s, route, key)?;
    s.db().execute(
        "INSERT OR REPLACE INTO settings(key,value) SELECT ?1,value FROM settings WHERE key=?2",
        rusqlite::params![survivor_key(route, keep)?, marker],
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use calendar_sync_core::Decision;
    use calendar_sync_providers::{Audience, Mirror, Receipt};
    use chrono::Duration;

    pub(crate) fn fixture() -> Result<(tempfile::TempDir, Store, Route, Event, Window)> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        crate::migration::set_observing(&store, false)?;
        let mut route = Route::new(
            Endpoint::parse("house/main")?,
            Endpoint::parse("work/main")?,
            Default::default(),
        )?;
        route.enabled = true;
        route.approved = Some(route.approval(&Audience::Unknown)?);
        store.save_route(&route)?;
        let mut source = calendar_sync_core::sample::source_events("normal")
            .remove(0)
            .1;
        let start = Utc::now() + Duration::days(3);
        source.title = "Original appointment".into();
        source.span = Span::Timed {
            start,
            end: start + Duration::minutes(30),
        };
        source.etag = Some("source-v1".into());
        source.notes.clear();
        source.evidence = Default::default();
        let page = Window {
            start: start - Duration::days(1),
            end: start + Duration::days(1),
        };
        Ok((dir, store, route, source, page))
    }
    pub(crate) fn owned(store: &Store, r: &Route, e: &Event, n: usize) -> Result<Event> {
        let mut copy = e.clone();
        copy.id = format!("item-{n}");
        copy.remote_id = copy.id.clone();
        copy.etag = Some(format!("saved-{n}"));
        let key = r.fragment_key(&e.id, n);
        copy.mirror_key = Some(key.clone());
        copy.title = "Busy".into();
        store.remember(
            &r.id,
            &Tracked {
                mirror: Mirror {
                    key,
                    title: "Busy".into(),
                    span: copy.span.clone(),
                    mobile_link: copy.mobile_link.clone(),
                },
                receipt: Receipt {
                    id: copy.remote_id.clone(),
                    etag: copy.etag.clone().unwrap(),
                },
            },
        )?;
        Ok(copy)
    }
    pub(crate) fn submit(store: &Store, m: &Managed, choice: &str) -> Result<Value> {
        let row = &m.items[0];
        let p = json!({"id":row["id"],"issued":row["issued"],"case":row["case"],
            "decision":choice,"standalone":true,"proof":row["proofs"][choice]});
        super::super::save(store, &p, &json!({"items":m.items}))
    }

    #[test]
    fn review_freezes_human_edit_and_reserves_an_independent_replacement_key() -> Result<()> {
        let (_dir, s, r, source, w) = fixture()?;
        let src = std::slice::from_ref(&source);
        let mut copy = owned(&s, &r, &source, 0)?;
        copy.etag = Some("human".into());
        let start = source.span.window().start;
        copy.span = Span::Timed {
            start,
            end: start + Duration::minutes(15),
        };
        let read = |event: &Event, complete: bool| {
            inspect(
                &s,
                &r,
                src,
                std::slice::from_ref(event),
                &w,
                complete,
                Utc::now(),
                |_| false,
            )
        };
        let changes = |m: &Managed| {
            m.holds.reconcile(
                &r,
                &Audience::Unknown,
                src,
                std::slice::from_ref(&copy),
                &s.tracked(&r.id)?,
                &w,
                |_| Decision::unknown("Busy"),
            )
        };
        let a = read(&copy, true)?;
        assert_eq!(a.items[0]["gap_minutes"], 15);
        assert!(changes(&a)?.is_empty());
        assert!(submit(&s, &read(&copy, false)?, "replace").is_err());
        submit(&s, &a, "independent")?;
        assert!(changes(&read(&copy, true)?)?.is_empty());
        submit(&s, &read(&copy, true)?, "undo")?;
        submit(&s, &read(&copy, true)?, "replace")?;
        let result = changes(&read(&copy, true)?)?;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].action, Action::Create);
        assert_eq!(result[0].mirror.span.window().start, copy.span.window().end);
        assert_ne!(result[0].mirror.key, copy.mirror_key.clone().unwrap());
        let mut newer = copy.clone();
        newer.etag = Some("human again".into());
        assert!(read(&newer, true)?.items[0]["decision"].is_null());
        Ok(())
    }

    #[test]
    fn review_never_authorizes_absence_from_an_empty_listing() -> Result<()> {
        let (_dir, s, r, source, w) = fixture()?;
        owned(&s, &r, &source, 0)?;
        let unavailable = inspect(
            &s,
            &r,
            std::slice::from_ref(&source),
            &[],
            &w,
            true,
            Utc::now(),
            |_| false,
        )?;
        assert!(submit(&s, &unavailable, "restore").is_err());
        let read = || {
            inspect(
                &s,
                &r,
                std::slice::from_ref(&source),
                &[],
                &w,
                true,
                Utc::now(),
                |_| true,
            )
        };
        submit(&s, &read()?, "suppress")?;
        assert!(!read()?.holds.exceptions.is_empty());
        submit(&s, &read()?, "restore")?;
        let restored = read()?;
        assert!(restored.holds.exceptions.is_empty());
        assert!(restored.holds.frozen.contains(&r.mirror_key(&source.id)));
        Ok(())
    }

    #[test]
    fn review_requires_two_exact_receipts_and_explicit_confirmation_before_removal() -> Result<()> {
        let (_dir, s, r, source, w) = fixture()?;
        let mut dest = vec![owned(&s, &r, &source, 0)?, owned(&s, &r, &source, 1)?];
        let read = |d: &[Event]| {
            inspect(
                &s,
                &r,
                std::slice::from_ref(&source),
                d,
                &w,
                true,
                Utc::now(),
                |_| false,
            )
        };
        let pair = read(&dest)?;
        assert_eq!(pair.items.len(), 1);
        assert!(pair.retire.is_empty());
        assert_eq!(pair.holds.frozen.len(), 2);
        submit(&s, &pair, "retire")?;
        let pending = read(&dest)?;
        assert_eq!(pending.retire.len(), 1);
        retirement_authorized(&s, &r, &pending.retire[0].mirror.key)?;
        submit(&s, &pending, "undo")?;
        assert!(read(&dest)?.retire.is_empty());
        assert!(retirement_authorized(&s, &r, &pending.retire[0].mirror.key).is_err());
        dest[1].etag = Some("changed".into());
        let changed = read(&dest)?;
        assert!(changed.retire.is_empty());
        assert!(
            changed
                .items
                .iter()
                .all(|i| i["proofs"]["retire"].is_null())
        );
        Ok(())
    }
}
