//! Re-read exactly the calendar direction and interval in a device-local baseline.
use super::{Direction, review, storage};
use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::Route;
use calendar_sync_providers::Window;
use chrono::Utc;
use chrono_tz::Tz;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Block {
    pub kind: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub busy: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Occurrence {
    pub state: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub blocks: BTreeMap<String, Block>,
}

impl Occurrence {
    fn interval(&self) -> (&str, &str, bool) {
        (&self.start, &self.end, self.all_day)
    }

    fn for_display(&self) -> Value {
        let mut matched = 0;
        let mut possible = 0;
        let mut independent = 0;
        for b in self.blocks.values() {
            match b.kind.as_str() {
                "synthesis" | "confirmed_foreign" => {
                    if b.busy && (b.start.as_str(), b.end.as_str(), b.all_day) == self.interval() {
                        matched += 1;
                    }
                }
                "independent" => independent += 1,
                _ => possible += 1,
            }
        }
        json!({"state":self.state,"start":self.start,"end":self.end,"all_day":self.all_day,
            "matched_blocks":matched,"possible_blocks":possible,"independent_events":independent})
    }
}

#[derive(Default)]
pub(super) struct Projection {
    pub occurrences: BTreeMap<String, Occurrence>,
    pub titles: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Metadata {
    saved_at: String,
    window: SavedWindow,
    occurrence_count: usize,
}

#[derive(Serialize, Deserialize)]
struct SavedWindow {
    #[serde(flatten)]
    range: Window,
    timezone: String,
}

impl SavedWindow {
    fn new(direction: &Direction, days: u32) -> Result<Self> {
        let zone = if direction.sample {
            chrono_tz::UTC
        } else {
            std::env::var("TZ").ok().and_then(|name| name.trim_start_matches(':').parse::<Tz>().ok())
                .or_else(|| iana_time_zone::get_timezone().ok()?.parse().ok())
                .context("Could not identify the system time zone for the baseline. Check the date and time settings.")?
        };
        let range = if direction.sample {
            direction.window(days)?
        } else {
            crate::agenda::date_window_in(
                Utc::now().with_timezone(&zone).date_naive(),
                u64::from(days),
                &zone,
            )?
        };
        Ok(Self {
            range,
            timezone: zone.name().into(),
        })
    }
}

fn capture(
    store: &Store,
    direction: &Direction,
    route: &Route,
    window: &SavedWindow,
    simulate: bool,
) -> Result<Projection> {
    // Either provider can fail. A partial read must never replace a stored baseline
    // or portray the unread side as a series of removals.
    let zone: Tz = window
        .timezone
        .parse()
        .context("The baseline's time zone is unavailable")?;
    let (source, destination) = direction.events(store, route, &window.range, simulate)?;
    let decisions = storage::decisions(store, direction.sample)?;
    Ok(review::analyze_in(
        route,
        &source,
        &destination,
        &decisions,
        direction.sample,
        &zone,
    )?
    .into_projection())
}

fn header(row: &rusqlite::Row) -> rusqlite::Result<(String, String, usize)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

fn parse_header((saved_at, window, occurrence_count): (String, String, usize)) -> Result<Metadata> {
    let window: SavedWindow =
        serde_json::from_str(&window).context("Cannot read the saved comparison window")?;
    ensure!(
        window.range.start < window.range.end,
        "The saved comparison window is invalid."
    );
    Ok(Metadata {
        saved_at,
        window,
        occurrence_count,
    })
}

pub(super) fn metadata(store: &Store, route: &str, sample: bool) -> Result<Value> {
    let row = store.db().query_row(
        "SELECT saved_at,window,occurrence_count FROM migration_baselines WHERE route=?1 AND sample=?2",
        params![route, sample], header,
    ).optional()?;
    Ok(serde_json::to_value(row.map(parse_header).transpose()?)?)
}

pub(super) fn save(
    store: &Store,
    direction: &Direction,
    days: u32,
    replace: bool,
) -> Result<Value> {
    let route = direction.route(store)?;
    let previous: Option<String> = store
        .db()
        .query_row(
            "SELECT saved_at FROM migration_baselines WHERE route=?1 AND sample=?2",
            params![route.id, direction.sample],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(
        replace || previous.is_none(),
        "This direction already has a baseline. Use compare, or choose --replace to save a new one."
    );
    let window = SavedWindow::new(direction, days)?;
    let snapshot = capture(store, direction, &route, &window, false)?;
    let saved = Metadata {
        saved_at: Utc::now().to_rfc3339(),
        window,
        occurrence_count: snapshot.occurrences.len(),
    };
    let changed = store.db().execute(
        "INSERT INTO migration_baselines(route,sample,saved_at,window,occurrence_count,coverage)
         SELECT ?1,?2,?3,?4,?5,?6 WHERE ?2 OR EXISTS (SELECT 1 FROM routes WHERE id=?1)
         ON CONFLICT(route,sample) DO UPDATE SET saved_at=excluded.saved_at,window=excluded.window,
         occurrence_count=excluded.occurrence_count,coverage=excluded.coverage WHERE ?7 AND migration_baselines.saved_at=?8",
        params![
            route.id,
            direction.sample,
            saved.saved_at,
            serde_json::to_string(&saved.window)?,
            saved.occurrence_count,
            serde_json::to_string(&snapshot.occurrences)?,
            replace, previous
        ],
    )?;
    ensure!(
        changed == 1,
        "The direction or baseline changed during the read. Refresh the review before saving."
    );
    Ok(json!({"route_id":route.id,"sample":direction.sample,"baseline":saved,"provider_writes":0}))
}

fn destination_changes(before: Option<&Occurrence>, after: Option<&Occurrence>) -> Value {
    let empty = BTreeMap::new();
    let old = before.map(|e| &e.blocks).unwrap_or(&empty);
    let new = after.map(|e| &e.blocks).unwrap_or(&empty);
    let added = new.keys().filter(|k| !old.contains_key(*k)).count();
    let removed = old.keys().filter(|k| !new.contains_key(*k)).count();
    let changed = old
        .iter()
        .filter(|(k, v)| new.get(*k).is_some_and(|n| n != *v))
        .count();
    json!({"added":added,"removed":removed,"changed":changed})
}

pub(super) fn differences(
    before: &BTreeMap<String, Occurrence>,
    now: &Projection,
) -> (Vec<Value>, BTreeMap<&'static str, usize>) {
    let ids: BTreeSet<_> = before.keys().chain(now.occurrences.keys()).collect();
    let mut summary = BTreeMap::from([
        ("added", 0),
        ("removed", 0),
        ("moved", 0),
        ("coverage_changed", 0),
        ("unchanged", 0),
    ]);
    let mut chronological = Vec::new();
    for id in ids {
        let old = before.get(id);
        let new = now.occurrences.get(id);
        let (change, interval) = match (old, new) {
            (Some(a), Some(b)) if a.interval() != b.interval() => ("moved", &b.start),
            (Some(a), Some(b)) if a != b => ("coverage_changed", &b.start),
            (Some(_), Some(b)) => ("unchanged", &b.start),
            (Some(a), None) => ("removed", &a.start),
            (None, Some(b)) => ("added", &b.start),
            (None, None) => unreachable!("each ID came from at least one window"),
        };
        *summary.entry(change).or_default() += 1;
        let row = json!({"id":id,"title":now.titles.get(id),"change":change,
            "before":old.map(Occurrence::for_display),"after":new.map(Occurrence::for_display),
            "destination_changes":destination_changes(old,new)});
        chronological.push((interval, id, row));
    }
    chronological.sort_unstable_by_key(|(start, id, _)| (*start, *id));
    (
        chronological.into_iter().map(|(_, _, row)| row).collect(),
        summary,
    )
}

pub(super) fn compare(store: &Store, direction: &Direction, simulate: bool) -> Result<Value> {
    let route = direction.route(store)?;
    let (head, coverage) = store.db().query_row(
        "SELECT saved_at,window,occurrence_count,coverage FROM migration_baselines WHERE route=?1 AND sample=?2",
        params![route.id, direction.sample], |r| Ok((header(r)?,r.get::<_,String>(3)?)),
    ).optional()?.context("Save a baseline for this direction before comparing coverage.")?;
    let saved = parse_header(head)?;
    let before: BTreeMap<String, Occurrence> =
        serde_json::from_str(&coverage).context("Cannot read the saved calendar coverage")?;
    ensure!(
        saved.occurrence_count == before.len(),
        "The saved coverage record is incomplete."
    );
    let now = capture(store, direction, &route, &saved.window, simulate)?;
    let (changes, summary) = differences(&before, &now);
    Ok(
        json!({"route_id":route.id,"sample":direction.sample,"baseline":saved,"provider_writes":0,
        "compared_at":Utc::now(),"simulated_unblock":simulate,"summary":summary,"changes":changes}),
    )
}
