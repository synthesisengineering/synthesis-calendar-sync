//! Owner-side, read-only comparison of calendars managed by another blocker.
//! A display relationship never becomes an ownership marker or provider write receipt.
mod review;
mod storage;
mod suggestions;
#[cfg(test)]
mod tests;

use crate::store::Store;
use anyhow::{Result, ensure};
use calendar_sync_core::{Endpoint, Route, agenda, fingerprint};
use calendar_sync_providers::{Event, Provider, Window};
use chrono::{Days, Local};
use clap::Subcommand;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
pub use storage::{
    export_confirmations, initialize, is_linked_destination, observing, replace_confirmations,
    set_observing, status,
};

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
        #[arg(required_unless_present = "sample", conflicts_with = "sample")]
        route: Option<String>,
        #[arg(long)]
        sample: bool,
        /// Ask the local model to rank unresolved candidates without changing a relationship.
        #[arg(long)]
        suggest: bool,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=366))]
        days: u32,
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
            route,
            sample,
            days,
            suggest,
        } => {
            if sample {
                let (route, source, destination) = review::example()?;
                let report = review::report(store, &route, &source, &destination, true, None)?;
                return Ok(suggestions::apply(report, suggest));
            }
            let route = store.route(&route.ok_or_else(|| anyhow::anyhow!("Choose a route"))?)?;
            let today = Local::now().date_naive();
            let window = crate::agenda::date_window(today, u64::from(days))?;
            let source = read(store, &route.from, &window)?;
            let destination = read(store, &route.to, &window)?;
            let mut report =
                review::report(store, &route, &source, &destination, false, Some(&window))?;
            report["through_exclusive"] = json!(today + Days::new(u64::from(days)));
            Ok(suggestions::apply(report, suggest))
        }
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
