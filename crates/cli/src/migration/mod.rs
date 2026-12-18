//! Owner-side, read-only comparison of calendars managed by another blocker.
//! A display relationship never becomes an ownership marker or provider write receipt.
mod baseline;
mod review;
mod storage;
mod suggestions;
pub(crate) use review::is_notion_block;
#[cfg(test)]
mod tests;

use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{Endpoint, Route, agenda, fingerprint};
use calendar_sync_providers::{Event, Provider, Window};
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn print_human(value: &Value) -> bool {
    let string = |v: &Value| v.as_str().unwrap_or_default().replace('_', " ");
    if let Some(blocks) = value["would_remove"].as_array() {
        println!(
            "Retirement preview · {} owned blocks · 0 calendar writes",
            blocks.len()
        );
        for block in blocks {
            println!(
                "  {} – {}   {}   ({}, ID {})",
                string(&block["start"]),
                string(&block["end"]),
                block["title"].as_str().unwrap_or("Busy"),
                string(&block["verification"]),
                block["id"].as_str().unwrap_or("?")
            );
        }
        if value["coverage_complete"] != true {
            if let Some(warning) = value["warning"].as_str() {
                println!("{warning}");
            } else {
                println!(
                    "{} pending operations need verification before removal.",
                    value["pending_work"]
                );
            }
        }
        return true;
    }
    if let Some(rows) = value["rows"].as_array()
        && value.get("unmatched_destination").is_some()
    {
        for row in rows {
            println!(
                "{} – {}   {}   ({})",
                string(&row["start"]),
                string(&row["end"]),
                row["title"].as_str().unwrap_or("Busy"),
                string(&row["state"])
            );
            for candidate in row["candidates"].as_array().into_iter().flatten() {
                println!(
                    "    {} · {}",
                    candidate["title"].as_str().unwrap_or("Busy"),
                    string(&candidate["kind"])
                );
            }
        }
        return true;
    }
    let saved = &value["baseline"];
    if !saved.is_object() || value.get("provider_writes").is_none() {
        return false;
    }
    println!(
        "Baseline saved {} · {} originals",
        string(&saved["saved_at"]),
        saved["occurrence_count"]
    );
    let w = &saved["window"];
    println!(
        "{} through {} (exclusive), {} · 0 calendar writes",
        string(&w["start_date"]),
        string(&w["end_date_exclusive"]),
        w["timezone"].as_str().unwrap_or("")
    );
    if let Some(changes) = value["changes"].as_array() {
        let counts = &value["summary"];
        println!(
            "{} unchanged, {} added, {} removed, {} moved, {} with changed coverage",
            counts["unchanged"],
            counts["added"],
            counts["removed"],
            counts["moved"],
            counts["coverage_changed"]
        );
        for row in changes.iter().filter(|r| r["change"] != "unchanged") {
            let describe = |part: &Value| {
                if part.is_null() {
                    return "outside the saved interval".into();
                }
                format!(
                    "{} – {} · {} · {} matched, {} possible",
                    string(&part["start"]),
                    string(&part["end"]),
                    string(&part["state"]),
                    part["matched_blocks"],
                    part["possible_blocks"]
                )
            };
            let title = row["title"]
                .as_str()
                .unwrap_or("Original no longer present");
            println!(
                "  {} · {}\n    {} → {}",
                title,
                string(&row["change"]),
                describe(&row["before"]),
                describe(&row["after"])
            );
            let delta = &row["destination_changes"];
            println!(
                "    Destination blocks · {} added, {} removed, {} changed",
                delta["added"], delta["removed"], delta["changed"]
            );
        }
    }
    true
}
pub use storage::{
    export_confirmations, initialize, is_linked_destination, observing, replace_confirmations,
    set_observing, status,
};

#[derive(Args)]
pub struct Direction {
    /// Saved calendar direction to examine.
    #[arg(required_unless_present = "sample", conflicts_with = "sample")]
    route: Option<String>,
    /// Use only the built-in invented calendars.
    #[arg(long)]
    sample: bool,
}

fn calendar_zone(sample: bool) -> Result<Tz> {
    if sample {
        return Ok(chrono_tz::UTC);
    }
    std::env::var("TZ")
        .ok()
        .and_then(|name| name.trim_start_matches(':').parse().ok())
        .or_else(|| iana_time_zone::get_timezone().ok()?.parse().ok())
        .context("Could not identify the time zone. Check this computer’s date and time settings.")
}

impl Direction {
    fn route(&self, store: &Store) -> Result<Route> {
        if self.sample {
            review::example_route()
        } else {
            store.route(
                self.route
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Choose a calendar direction"))?,
            )
        }
    }

    fn window(&self, days: u32, zone: &Tz) -> Result<Window> {
        let date = if self.sample {
            NaiveDate::from_ymd_opt(2027, 3, 16).unwrap()
        } else {
            Utc::now().with_timezone(zone).date_naive()
        };
        crate::agenda::date_window_in(date, u64::from(days), zone)
    }

    fn events(
        &self,
        store: &Store,
        route: &Route,
        w: &Window,
        simulate_unblock: bool,
    ) -> Result<(Vec<Event>, Vec<Event>)> {
        if self.sample {
            let (_, originals, mut copies) = review::example()?;
            if simulate_unblock {
                copies.retain(|event| event.id != "legacy-band");
            }
            return Ok((originals, copies));
        }
        ensure!(
            !simulate_unblock,
            "The unblock demonstration requires invented calendars."
        );
        Ok((read(store, &route.from, w)?, read(store, &route.to, w)?))
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Show this profile's calendar-writing mode and locally reviewed relationships.
    Status,
    /// Stop provider writes; existing calendars and foreign rules remain available to read.
    Observe,
    /// Allow separately approved routes to write on the authorized sync device.
    Leave {
        #[arg(long)]
        confirm: bool,
        /// Configure this profile's private, one-computer authority before activating it.
        #[arg(long, value_name = "DEVICE_NAME")]
        single_computer: Option<String>,
    },
    /// Compare one source and destination direction, or practice on invented events.
    Review {
        #[command(flatten)]
        direction: Direction,
        /// Ask the local model to rank unresolved candidates without changing a relationship.
        #[arg(long)]
        suggest: bool,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=366))]
        days: u32,
    },
    /// Save a private, read-only record of coverage before changing a blocker.
    Baseline {
        #[command(flatten)]
        direction: Direction,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=366))]
        days: u32,
        /// Replace this direction’s previous saved baseline.
        #[arg(long)]
        replace: bool,
    },
    /// Read both calendars again over the exact dates in the saved baseline.
    Compare {
        #[command(flatten)]
        direction: Direction,
        /// Show what would change if the example's legacy Busy block disappeared.
        #[arg(long, requires = "sample")]
        simulate_unblock: bool,
    },
    /// Group a reviewed foreign copy with its original on this profile.
    Confirm {
        candidate: String,
        #[arg(long)]
        sample: bool,
    },
    /// Mark a reviewed overlap as an independent event.
    Independent {
        candidate: String,
        #[arg(long)]
        sample: bool,
    },
    /// Remove a local grouping or independent-event decision.
    Undo {
        relation: String,
        #[arg(long)]
        sample: bool,
    },
}

pub fn run(store: &Store, cmd: Command) -> Result<Value> {
    match cmd {
        Command::Status => status(store),
        Command::Observe => {
            crate::set_observation(store, true)?;
            let mut result = status(store)?;
            let authority = crate::coordination::status(store)?;
            result["settling"] = json!(authority["settling"].as_bool().unwrap_or(false));
            result["previously_issued"] = json!(authority["in_flight"].as_i64().unwrap_or(0));
            Ok(result)
        }
        Command::Leave {
            confirm,
            single_computer,
        } => {
            ensure!(
                confirm,
                "Review each direction and confirm leaving observation with --confirm."
            );
            if let Some(device) = single_computer {
                use crate::coordination;
                let directory = store.dir.canonicalize()?.join("single-computer-authority");
                coordination::run(
                    store,
                    coordination::Command::Attach {
                        device: device.clone(),
                        local: Some(directory),
                        ssh: None,
                        lease_seconds: 900,
                    },
                )?;
                coordination::run(store, coordination::Command::Enroll { device })?;
            }
            crate::set_observation(store, false)?;
            status(store)
        }
        Command::Review {
            direction,
            days,
            suggest,
        } => {
            let route = direction.route(store)?;
            let zone = calendar_zone(direction.sample)?;
            let window = direction.window(days, &zone)?;
            let (source, destination) = direction.events(store, &route, &window, false)?;
            let mut report = review::report(
                store,
                &route,
                &source,
                &destination,
                direction.sample,
                Some(&window),
            )?;
            report["through_exclusive"] = json!(window.end.with_timezone(&zone).date_naive());
            report["baseline"] = baseline::metadata(store, &route.id, direction.sample)?;
            Ok(suggestions::apply(report, suggest))
        }
        Command::Baseline {
            direction,
            days,
            replace,
        } => baseline::save(store, &direction, days, replace),
        Command::Compare {
            direction,
            simulate_unblock,
        } => baseline::compare(store, &direction, simulate_unblock),
        Command::Confirm { candidate, sample } => {
            storage::decide(store, &candidate, sample, "linked")
        }
        Command::Independent { candidate, sample } => {
            storage::decide(store, &candidate, sample, "independent")
        }
        Command::Undo { relation, sample } => storage::undo(store, &relation, sample),
    }
}

fn read(store: &Store, endpoint: &Endpoint, window: &Window) -> Result<Vec<Event>> {
    Provider::open(&store.provider_account(&endpoint.account)?)?.events(&endpoint.calendar, window)
}

pub struct Coverage {
    /// Stable source occurrence IDs held from creating or changing outgoing blocks.
    pub hold: BTreeSet<String>,
}

pub fn protected_sources(
    store: &Store,
    route: &Route,
    source: &[Event],
    destination: &[Event],
) -> Result<BTreeSet<String>> {
    let relations = storage::decisions(store, false)?;
    Ok(review::analyze(route, source, destination, &relations, false)?.held)
}

pub fn linked_outputs(store: &Store, route: &Route, source: &[Event]) -> Result<BTreeSet<String>> {
    let linked: BTreeSet<_> = storage::decisions(store, false)?
        .into_iter()
        .filter(|r| r.disposition == "linked")
        .map(|r| r.destination)
        .collect();
    Ok(source
        .iter()
        .filter(|e| linked.contains(&item_key(&route.from, &e.id)))
        .map(|e| e.id.clone())
        .collect())
}

pub fn coverage(
    store: &Store,
    route: &Route,
    source: &[Event],
    destination: &[Event],
) -> Result<Coverage> {
    let held = protected_sources(store, route, source, destination)?;
    Ok(Coverage {
        hold: source
            .iter()
            .filter(|e| held.contains(&route.source_ref(&e.id)))
            .map(|e| e.id.clone())
            .collect(),
    })
}

fn item_key(endpoint: &Endpoint, event_id: &str) -> String {
    fingerprint(&[&endpoint.label(), event_id])
}

pub fn group(store: &Store, mut items: Vec<agenda::Item>) -> Result<Vec<agenda::Item>> {
    let links: BTreeMap<_, _> = storage::decisions(store, false)?
        .into_iter()
        .filter(|r| r.disposition == "linked")
        .map(|r| (r.destination, r.source))
        .collect();
    let positions: BTreeMap<_, _> = items
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.clone(), i))
        .collect();
    let mut folded = BTreeSet::new();
    for (dest, source) in links {
        let Some(&di) = positions.get(&dest) else {
            continue;
        };
        items[di].editable = false;
        items[di].open_url = None;
        items[di].standalone_copy = true;
        // An absent original or a contradictory chain must leave this event visible.
        let Some(&si) = positions.get(&source) else {
            continue;
        };
        if di == si || items[si].standalone_copy {
            continue;
        }
        let copy = &items[di];
        let view = agenda::CopyView {
            id: copy.id.clone(),
            endpoint: copy.endpoint.clone(),
            calendar: copy.calendar.clone(),
            title: copy.title.clone(),
            start: copy.start.clone(),
            end: copy.end.clone(),
            all_day: copy.all_day,
        };
        let descendants = std::mem::take(&mut items[di].copies);
        items[si].copies.push(view);
        items[si].copies.extend(descendants);
        folded.insert(dest);
    }
    items.retain(|i| !folded.contains(&i.id));
    for item in &mut items {
        item.copies
            .sort_by(|a, b| (&a.calendar, &a.start, &a.id).cmp(&(&b.calendar, &b.start, &b.id)));
    }
    Ok(items)
}
