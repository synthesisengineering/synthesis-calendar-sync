use super::{
    item_key,
    storage::{self, Evidence, Relation},
};
use crate::store::Store;
use anyhow::{Result, ensure};
use calendar_sync_core::{Endpoint, Policy, Route, bounds, fingerprint, sample};
use calendar_sync_providers::{Event, Span, Window};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type TimeRange = (DateTime<Utc>, DateTime<Utc>);
fn times(span: &Span, zone: &impl TimeZone) -> Result<TimeRange> {
    span.validate()?;
    match span {
        Span::Timed { start, end } => Ok((*start, *end)),
        Span::AllDay { start, end } => {
            let w = crate::agenda::date_window_in(*start, (*end - *start).num_days() as u64, zone)?;
            Ok((w.start, w.end))
        }
    }
}
fn references(notes: &str) -> impl Iterator<Item = &str> {
    notes
        .split(|c: char| {
            c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | '[' | ']')
        })
        .map(|s| s.trim_end_matches(['.', ',', ';']))
        .filter(|s| s.starts_with("https://"))
}
/// A link is evidence for review. Only a block-specific marker should stop a
/// source from being relayed. Neither identifies the original or proves ownership.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Notion {
    None,
    Link,
    Block,
}

fn notion_marker(notes: &str) -> Notion {
    let mut result = Notion::None;
    for line in notes.lines().map(str::trim) {
        // Calendar clients can flatten a formatted attribution to plain text.
        if line.trim_end_matches('.') == "Event blocked with Notion Calendar" {
            return Notion::Block;
        }
        for url in references(line) {
            let rest = &url["https://".len()..];
            let base = rest.split('#').next().unwrap_or_default();
            let (path, query) = base.split_once('?').unwrap_or((base, ""));
            let (host, path) = path.split_once('/').unwrap_or((path, ""));
            let legacy = host.eq_ignore_ascii_case("calendar.notion.so")
                || host.eq_ignore_ascii_case("calendar.notion.com");
            let product = (host.eq_ignore_ascii_case("www.notion.com")
                || host.eq_ignore_ascii_case("notion.com"))
                && matches!(path, "product/calendar" | "product/calendar/");
            if !legacy && !product {
                continue;
            }
            let dedicated = query
                .split('&')
                .any(|part| part.strip_prefix("amp;").unwrap_or(part) == "source=blockedEvent");
            if dedicated
                || (line.starts_with("Event blocked with ") && line.contains("Notion Calendar"))
            {
                return Notion::Block;
            }
            if legacy {
                result = Notion::Link;
            }
        }
    }
    result
}

pub(crate) fn is_notion_block(event: &Event) -> bool {
    notion_marker(&event.notes) == Notion::Block
}
fn label(event: &Event) -> &str {
    if event.title.trim().is_empty() {
        "Busy"
    } else {
        &event.title
    }
}

#[derive(Serialize)]
struct Candidate {
    id: String,
    destination_ref: String,
    busy: bool,
    relation_id: Option<String>,
    kind: &'static str,
    title: String,
    start: String,
    end: String,
    all_day: bool,
    evidence: Vec<&'static str>,
    confirmed: bool,
    independent: bool,
    can_confirm: bool,
}
#[derive(Serialize)]
struct Row {
    id: String,
    title: String,
    start: String,
    end: String,
    all_day: bool,
    state: &'static str,
    evidence: Vec<&'static str>,
    candidates: Vec<Candidate>,
}
pub(super) struct Analysis {
    rows: Vec<Row>,
    evidence: Vec<Evidence>,
    unmatched: Vec<Value>,
    relations: Vec<Value>,
    pub held: BTreeSet<String>,
}

impl Analysis {
    /// Titles are available only for the current display. The stored projection has
    /// stable occurrence references and availability evidence, independent of titles.
    pub(super) fn into_projection(self) -> super::baseline::Projection {
        use super::baseline::{Block, Occurrence, Projection};
        let mut projection = Projection::default();
        for row in self.rows {
            let blocks = row
                .candidates
                .into_iter()
                .map(|c| {
                    (
                        c.destination_ref,
                        Block {
                            kind: c.kind.into(),
                            start: c.start,
                            end: c.end,
                            all_day: c.all_day,
                            busy: c.busy,
                        },
                    )
                })
                .collect();
            projection.titles.insert(row.id.clone(), row.title);
            projection.occurrences.insert(
                row.id,
                Occurrence {
                    state: row.state.into(),
                    start: row.start,
                    end: row.end,
                    all_day: row.all_day,
                    blocks,
                },
            );
        }
        projection
    }
}
struct Indexed<'a> {
    event: &'a Event,
    key: String,
    range: TimeRange,
    notion: Notion,
}
pub(super) fn analyze(
    route: &Route,
    source: &[Event],
    destination: &[Event],
    decisions: &[Relation],
    sample: bool,
) -> Result<Analysis> {
    analyze_in(
        route,
        source,
        destination,
        decisions,
        sample,
        &super::calendar_zone(sample)?,
    )
}

pub(super) fn analyze_in(
    route: &Route,
    source: &[Event],
    destination: &[Event],
    decisions: &[Relation],
    sample: bool,
    zone: &impl TimeZone,
) -> Result<Analysis> {
    let mut rows = Vec::new();
    let mut evidence = Vec::new();
    let mut held = BTreeSet::new();
    let mut matched = BTreeSet::new();
    let linked_dest: BTreeSet<_> = decisions
        .iter()
        .filter(|r| r.disposition == "linked")
        .map(|r| r.destination.as_str())
        .collect();
    let selected: BTreeMap<_, _> = decisions
        .iter()
        .filter(|r| r.route == route.id)
        .map(|r| ((r.source.as_str(), r.destination.as_str()), r))
        .collect();
    let mut by_source: BTreeMap<&str, Vec<&Relation>> = BTreeMap::new();
    for r in selected.values() {
        by_source.entry(&r.source).or_default().push(*r);
    }
    let mut dest = Vec::new();
    let mut by_key = BTreeMap::new();
    let mut markers: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut urls: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for event in destination {
        let i = dest.len();
        let key = item_key(&route.to, &event.id);
        ensure!(
            by_key.insert(key.clone(), i).is_none(),
            "Destination snapshot contains duplicate occurrence identities. Review again."
        );
        if let Some(k) = &event.mirror_key {
            markers.entry(k).or_default().push(i);
        }
        for url in references(&event.notes) {
            urls.entry(url).or_default().push(i);
        }
        dest.push(Indexed {
            event,
            key,
            range: times(&event.span, zone)?,
            notion: notion_marker(&event.notes),
        });
    }
    let mut starts: Vec<_> = dest
        .iter()
        .enumerate()
        .map(|(i, d)| (d.range.0, i))
        .collect();
    starts.sort();
    let mut cursor = 0;
    let mut active: BTreeSet<(DateTime<Utc>, usize)> = BTreeSet::new();
    let mut seen_source = BTreeSet::new();
    let mut originals = Vec::new();
    for event in source
        .iter()
        .filter(|e| !e.free && !e.declined && e.mirror_key.is_none())
    {
        ensure!(
            seen_source.insert(&event.id),
            "Source snapshot contains duplicate occurrence identities. Review again."
        );
        originals.push((times(&event.span, zone)?, event));
    }
    originals.sort_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
    let mut labels: BTreeMap<String, String> = dest
        .iter()
        .map(|d| (d.key.clone(), label(d.event).into()))
        .collect();
    for ((start, end), s) in originals {
        let key = item_key(&route.from, &s.id);
        labels.insert(key.clone(), label(s).into());
        let reference = route.source_ref(&s.id);
        if is_notion_block(s) {
            // A returning copy cannot establish a relationship to another
            // original. Keep it visible to the owner and freeze its sync key.
            held.insert(reference.clone());
            let (start, end, all_day) = bounds(&s.span);
            rows.push(Row {
                id: reference,
                title: label(s).into(),
                start,
                end,
                all_day,
                state: "possible_notion_copy",
                evidence: vec![
                    "Source carries a Notion Calendar block marker. Sync is paused for this entry.",
                ],
                candidates: vec![],
            });
            continue;
        }
        let marker = route.mirror_key(&s.id);
        while cursor < starts.len() && starts[cursor].0 < end {
            let i = starts[cursor].1;
            active.insert((dest[i].range.1, i));
            cursor += 1;
        }
        while active.first().is_some_and(|(until, _)| *until <= start) {
            active.pop_first();
        }
        let mut choices: BTreeSet<_> = active
            .iter()
            .map(|(_, i)| *i)
            .filter(|&i| dest[i].range.0 < end)
            .collect();
        choices.extend(markers.get(marker.as_str()).into_iter().flatten().copied());
        if let Some(url) = s.open_url.as_deref() {
            choices.extend(urls.get(url).into_iter().flatten().copied());
        }
        let linked = by_source.get(key.as_str()).map_or(&[][..], Vec::as_slice);
        for r in linked {
            if let Some(i) = by_key.get(&r.destination) {
                choices.insert(*i);
            }
        }
        let mut list = Vec::new();
        let (mut own, mut legacy, mut stale, mut exact, mut overlap) = (0, 0, 0, 0, 0);
        let mut ambiguous = false;
        for i in choices {
            let d = &dest[i];
            let e = d.event;
            let verified = route.protected()
                && !e.evidence.altered
                && !e.evidence.invitation
                && e.mirror_key.as_deref() == Some(&marker);
            if e.mirror_key.is_some() && !verified {
                continue;
            }
            let prior = selected.get(&(key.as_str(), d.key.as_str())).copied();
            let confirmed = prior.is_some_and(|r| r.disposition == "linked");
            let independent = prior.is_some_and(|r| r.disposition == "independent");
            let other_original = linked_dest.contains(d.key.as_str()) && !confirmed;
            if (e.free || e.declined) && !confirmed && !verified {
                continue;
            }
            let same = e.span == s.span;
            let same_uid = s
                .ical_uid
                .as_ref()
                .is_some_and(|uid| !uid.is_empty() && e.ical_uid.as_ref() == Some(uid));
            let direct = s
                .open_url
                .as_ref()
                .is_some_and(|url| references(&e.notes).any(|u| u == url));
            let mut why = Vec::new();
            if verified {
                why.push("Provider marker identifies this Synthesis route and source occurrence.");
            }
            if confirmed {
                why.push("You confirmed this destination as a copy of this original.");
            }
            if independent {
                why.push("You marked these as independent events.");
            }
            if other_original {
                why.push("This destination already has another confirmed original.");
            }
            if direct {
                why.push("Destination contains the exact provider link to this original.");
            }
            if d.notion == Notion::Block {
                why.push("Destination carries a Notion Calendar block marker. The original is unverified.");
            } else if d.notion == Notion::Link {
                why.push("Destination contains a Notion Calendar link. Its creator is unverified.");
            }
            if same_uid {
                why.push("Both events share an iCalendar UID. They may be copies of the same invitation.");
            }
            if same {
                why.push("Start, end and all-day status match.");
            } else if start < d.range.1 && end > d.range.0 {
                why.push("The intervals overlap but their bounds differ.");
            } else {
                why.push("The destination has moved outside the original interval.");
            }
            if e.free || e.declined {
                why.push("The destination currently provides no busy coverage.");
            }
            let relation = Relation {
                id: fingerprint(&[
                    "migration-relation-v1",
                    if sample { "sample" } else { "live" },
                    &route.id,
                    &key,
                    &d.key,
                ]),
                route: route.id.clone(),
                source: key.clone(),
                destination: d.key.clone(),
                remote: storage::remote_key(&route.to, &e.remote_id),
                disposition: String::new(),
            };
            let token = fingerprint(&[
                "migration-evidence-v1",
                &relation.id,
                &serde_json::to_string(&(s, e))?,
            ]);
            let can_confirm = !verified && !other_original && !linked_dest.contains(key.as_str());
            if can_confirm {
                evidence.push(Evidence {
                    token: token.clone(),
                    relation,
                });
            }
            let kind = if verified {
                "synthesis"
            } else if confirmed {
                "confirmed_foreign"
            } else if independent || other_original {
                "independent"
            } else if direct {
                "source_link"
            } else if same_uid {
                "shared_invitation"
            } else if d.notion != Notion::None {
                "possible_notion"
            } else if same {
                "same_interval"
            } else {
                "overlap"
            };
            if !independent && !other_original {
                if same && !e.free && !e.declined {
                    exact += 1;
                }
                if verified {
                    own += 1;
                }
                if confirmed {
                    legacy += 1;
                }
                if (verified || confirmed) && (!same || e.free || e.declined) {
                    stale += 1;
                }
                if !verified && !confirmed {
                    overlap += 1;
                }
                ambiguous |= !verified;
            }
            matched.insert(i);
            let (ds, de, ad) = bounds(&e.span);
            list.push(Candidate {
                id: token,
                destination_ref: d.key.clone(),
                busy: !e.free && !e.declined,
                relation_id: prior.map(|r| r.id.clone()),
                kind,
                title: label(e).into(),
                start: ds,
                end: de,
                all_day: ad,
                evidence: why,
                confirmed,
                independent,
                can_confirm,
            });
        }
        let upstream = linked_dest.contains(key.as_str());
        if upstream || ambiguous {
            held.insert(reference.clone());
        }
        let state = if upstream {
            "upstream_copy"
        } else if exact > 1 || own > 1 || legacy > 1 {
            "possible_duplicate"
        } else if stale > 0 {
            "stale"
        } else if overlap > 0 {
            "needs_review"
        } else if own > 0 {
            "verified_synthesis"
        } else if legacy > 0 {
            "confirmed_legacy"
        } else {
            "uncovered"
        };
        let mut why = match state {
            "upstream_copy" => vec!["This is a confirmed availability copy from another calendar."],
            "possible_duplicate" => vec!["More than one destination may cover this occurrence."],
            "stale" => {
                vec!["A linked or marked destination differs from the source’s busy interval."]
            }
            "needs_review" => {
                vec!["Review the destination evidence before treating this occurrence as covered."]
            }
            "uncovered" => {
                vec!["No matching busy block was found in the completed destination read."]
            }
            _ => vec![],
        };
        if linked
            .iter()
            .any(|r| r.disposition == "linked" && !by_key.contains_key(&r.destination))
        {
            why.push("A previously confirmed copy is missing from this time window.");
        }
        let (a, b, day) = bounds(&s.span);
        list.sort_by(|a, b| (&a.start, &a.title, &a.id).cmp(&(&b.start, &b.title, &b.id)));
        rows.push(Row {
            id: reference,
            title: label(s).into(),
            start: a,
            end: b,
            all_day: day,
            state,
            evidence: why,
            candidates: list,
        });
    }
    let unmatched = dest
        .iter()
        .enumerate()
        .filter(|(i, d)| !matched.contains(i) && !d.event.free && !d.event.declined)
        .map(|(_, d)| {
            let (start, end, all_day) = bounds(&d.event.span);
            let kind = if d.event.mirror_key.is_some() {
                "synthesis_marker"
            } else if d.notion != Notion::None {
                "possible_notion"
            } else {
                "unpaired"
            };
            json!({"title":label(d.event), "start":start, "end":end, "all_day":all_day, "kind":kind})
        })
        .collect();
    let relations=selected.values().map(|r|json!({"id":r.id,"source":labels.get(&r.source),"destination":labels.get(&r.destination),"disposition":r.disposition})).collect();
    Ok(Analysis {
        rows,
        evidence,
        held,
        unmatched,
        relations,
    })
}

pub(super) fn report(
    store: &Store,
    route: &Route,
    source: &[Event],
    dest: &[Event],
    sample: bool,
    window: Option<&Window>,
) -> Result<Value> {
    let analysis = analyze(
        route,
        source,
        dest,
        &storage::decisions(store, sample)?,
        sample,
    )?;
    storage::remember(store, &route.id, sample, &analysis.evidence)?;
    let mut summary = BTreeMap::new();
    for row in &analysis.rows {
        *summary.entry(row.state).or_insert(0usize) += 1;
    }
    Ok(
        json!({"route_id":route.id,"from":route.from.label(),"to":route.to.label(),"sample":sample,"window":window,
        "mode":if storage::observing(store)?{"observation"}else{"managed"},"rows":analysis.rows,"summary":summary,
        "relations":analysis.relations,"unmatched_destination":analysis.unmatched,"provider_writes":0}),
    )
}

pub(super) fn example_route() -> Result<Route> {
    Route::new(
        Endpoint::parse("google/example-household")?,
        Endpoint::parse("outlook/example-desk")?,
        Policy::default(),
    )
}

pub(super) fn example() -> Result<(Route, Vec<Event>, Vec<Event>)> {
    let mut original: Vec<_> = sample::source_events("normal")
        .into_iter()
        .map(|(_, e, _)| e)
        .collect();
    let route = example_route()?;
    original[0].ical_uid = Some("school-fitting@example.invalid".into());
    original[0].open_url =
        Some("https://calendar.google.com/calendar/event?eid=example-fitting".into());
    let make = |e: &Event, id: &str, title: &str| {
        let mut d = e.clone();
        d.id = id.into();
        d.remote_id = id.into();
        d.title = title.into();
        d.notes.clear();
        d.ical_uid = None;
        d.open_url = None;
        d
    };
    let mut legacy = make(&original[0], "legacy-band", "Busy");
    legacy.notes="Reference: https://calendar.notion.so/calendar/example and https://calendar.google.com/calendar/event?eid=example-fitting".into();
    let mut own = make(&original[1], "verified-focus", "Focus time");
    own.mirror_key = Some(route.mirror_key(&original[1].id));
    let mut overlap = make(&original[2], "separate-review", "Independent studio review");
    if let Span::Timed { start, end } = &mut overlap.span {
        *start += Duration::minutes(5);
        *end += Duration::minutes(5);
    }
    let mut extra = make(&original[0], "previous-coverage", "Unavailable");
    extra.ical_uid = original[0].ical_uid.clone();
    Ok((route, original, vec![legacy, own, overlap, extra]))
}
