//! Shared availability projection. External mutations are performed only by the application.
pub mod agenda;
pub mod model;
pub mod sample;

use anyhow::{Result, ensure};
use calendar_sync_providers::{Audience, Event, Mirror, Receipt, Span, Window};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub fn fingerprint(fields: &[&str]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub account: String,
    pub calendar: String,
}

impl Endpoint {
    pub fn parse(value: &str) -> Result<Self> {
        let (account, calendar) = value
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("Use account/calendar-id"))?;
        ensure!(
            !account.trim().is_empty() && !calendar.trim().is_empty(),
            "Both account and calendar are required"
        );
        Ok(Self {
            account: account.into(),
            calendar: calendar.into(),
        })
    }
    pub fn label(&self) -> String {
        format!("{}/{}", self.account, self.calendar)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Family,
    Flexible,
    Focus,
    Firm,
    Unknown,
}

impl std::str::FromStr for Category {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "family" => Self::Family,
            "flexible" => Self::Flexible,
            "focus" => Self::Focus,
            "firm" => Self::Firm,
            "unknown" => Self::Unknown,
            _ => anyhow::bail!("Use family, flexible, focus, firm or unknown"),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Decision {
    pub category: Category,
    pub status: String,
}

impl Decision {
    pub fn unknown(status: &str) -> Self {
        Self {
            category: Category::Unknown,
            status: status.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub guidance: bool,
    pub reason_readers: BTreeSet<String>,
    pub guidance_readers: BTreeSet<String>,
    pub book_over_focus: bool,
}

impl Policy {
    pub fn uses_classification(&self, audience: &Audience) -> bool {
        [Category::Family, Category::Flexible, Category::Focus]
            .into_iter()
            .any(|category| self.title(category, audience) != "Busy")
    }

    pub fn title(&self, category: Category, audience: &Audience) -> &'static str {
        let Audience::Readers(readers) = audience else {
            return "Busy";
        };
        if !self.guidance || readers.is_empty() {
            return "Busy";
        }
        let covers = |accepted: &BTreeSet<String>| {
            readers.iter().all(|r| {
                let s = r.trim().to_lowercase();
                !s.is_empty() && accepted.contains(&s)
            })
        };
        let reason = covers(&self.reason_readers);
        let instruction =
            covers(&self.guidance_readers) && (category != Category::Focus || self.book_over_focus);
        match (category, reason, instruction) {
            (Category::Family, true, true) => "Family commitment — please ask before booking",
            (Category::Focus, true, true) => "Focus time — may book over",
            (Category::Flexible, true, true) => "Flexible — ask if this time is needed",
            (Category::Family, true, false) => "Family commitment",
            (Category::Focus, true, false) => "Focus time",
            (Category::Flexible, true, false) => "Flexible",
            (Category::Family, false, true) => "Please ask before booking",
            (Category::Focus, false, true) => "May book over",
            (Category::Flexible, false, true) => "Ask if this time is needed",
            _ => "Busy",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Route {
    pub id: String,
    pub from: Endpoint,
    pub to: Endpoint,
    pub policy: Policy,
    pub enabled: bool,
    pub overrides: BTreeMap<String, Category>,
    pub excluded: BTreeSet<String>,
    #[serde(default)]
    pub approved: Option<String>,
}

impl Route {
    pub fn new(from: Endpoint, to: Endpoint, policy: Policy) -> Result<Self> {
        ensure!(
            from != to,
            "Choose distinct source and destination calendars"
        );
        let id = fingerprint(&[
            "route-v1",
            &from.account,
            &from.calendar,
            &to.account,
            &to.calendar,
        ])[..24]
            .to_owned();
        Ok(Self {
            id,
            from,
            to,
            policy,
            enabled: false,
            overrides: BTreeMap::new(),
            excluded: BTreeSet::new(),
            approved: None,
        })
    }
    pub fn source_ref(&self, event: &str) -> String {
        fingerprint(&["source-v1", &self.from.account, &self.from.calendar, event])[..32].to_owned()
    }
    fn prefix(&self) -> String {
        format!("scs1-{}-", self.id)
    }
    pub fn approval(&self, audience: &Audience) -> Result<String> {
        let readers = match audience {
            Audience::Unknown => None,
            Audience::Readers(v) => Some(
                v.iter()
                    .map(|s| s.trim().to_lowercase())
                    .collect::<BTreeSet<_>>(),
            ),
        };
        let value = serde_json::to_string(&(
            &self.from,
            &self.to,
            &self.policy,
            &self.overrides,
            &self.excluded,
            readers,
        ))?;
        Ok(fingerprint(&["approval-v1", &value]))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tracked {
    pub mirror: Mirror,
    pub receipt: Receipt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Update,
    Keep,
    Remove,
}

#[derive(Clone, Debug)]
pub struct Change {
    pub action: Action,
    pub mirror: Mirror,
    pub previous: Option<Receipt>,
    pub source_ref: Option<String>,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub source: String,
    pub destination: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub title: String,
    pub status: String,
    pub action: Action,
    pub source_ref: Option<String>,
}

pub fn bounds(span: &Span) -> (String, String, bool) {
    match span {
        Span::Timed { start, end } => (start.to_rfc3339(), end.to_rfc3339(), false),
        Span::AllDay { start, end } => (start.to_string(), end.to_string(), true),
    }
}

pub fn rows(route: &Route, changes: &[Change]) -> Vec<Row> {
    let mut out: Vec<_> = changes
        .iter()
        .map(|item| {
            let (start, end, all_day) = bounds(&item.mirror.span);
            Row {
                source: route.from.label(),
                destination: route.to.label(),
                start,
                end,
                all_day,
                title: item.mirror.title.clone(),
                status: item.status.clone(),
                action: item.action,
                source_ref: item.source_ref.clone(),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (&a.start, &a.end, &a.destination, &a.source_ref).cmp(&(
            &b.start,
            &b.end,
            &b.destination,
            &b.source_ref,
        ))
    });
    out
}

fn intersects(span: &Span, window: &Window) -> bool {
    match span {
        Span::Timed { start, end } => *start < window.end && *end > window.start,
        Span::AllDay { start, end } => {
            start.and_hms_opt(0, 0, 0).unwrap().and_utc() < window.end
                && end.and_hms_opt(0, 0, 0).unwrap().and_utc() > window.start
        }
    }
}

/// Call only with complete source and destination snapshots for the same window.
pub fn reconcile(
    route: &Route,
    audience: &Audience,
    source: &[Event],
    destination: &[Event],
    tracked: &BTreeMap<String, Tracked>,
    window: &Window,
    mut classify: impl FnMut(&Event) -> Decision,
) -> Result<Vec<Change>> {
    let prefix = route.prefix();
    let mut remote = BTreeMap::new();
    for event in destination {
        let Some(key) = &event.mirror_key else {
            continue;
        };
        if !key.starts_with(&prefix) {
            continue;
        }
        let suffix = &key[prefix.len()..];
        ensure!(
            suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid ownership marker"
        );
        let etag = event
            .etag
            .as_ref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("An owned block is missing its revision; refresh the calendar")
            })?;
        let stored = Tracked {
            mirror: Mirror {
                mobile_link: event.mobile_link.clone(),
                key: key.clone(),
                title: event.title.clone(),
                span: event.span.clone(),
            },
            receipt: Receipt {
                id: event.remote_id.clone(),
                etag: etag.clone(),
            },
        };
        ensure!(
            remote.insert(key.clone(), stored).is_none(),
            "Duplicate ownership markers; resolve the duplicate before syncing"
        );
    }
    let mut changes = Vec::new();
    let mut seen = BTreeSet::new();
    for event in source {
        if event.free || event.declined || event.mirror_key.is_some() {
            continue;
        }
        let source_ref = route.source_ref(&event.id);
        if route.excluded.contains(&source_ref) {
            continue;
        }
        let key = format!("{prefix}{source_ref}");
        ensure!(
            seen.insert(key.clone()),
            "Duplicate source occurrence; refresh the calendar"
        );
        let decision = classify(event);
        let mut category = decision.category;
        let mut status = decision.status;
        if category != Category::Unknown
            && let Some(value) = route.overrides.get(&source_ref)
        {
            category = *value;
            status = "Owner override".into();
        }
        let mirror = Mirror {
            mobile_link: event
                .ical_uid
                .as_deref()
                .filter(|uid| !uid.is_empty())
                .map(|uid| fingerprint(&["mobile-v1", &key, uid])),
            key: key.clone(),
            title: route.policy.title(category, audience).into(),
            span: event.span.clone(),
        };
        let current = remote.remove(&key);
        let previous = current
            .as_ref()
            .or_else(|| tracked.get(&key))
            .map(|v| v.receipt.clone());
        let action = match &current {
            Some(v) if v.mirror == mirror => Action::Keep,
            _ if previous.is_some() => Action::Update,
            _ => Action::Create,
        };
        changes.push(Change {
            action,
            mirror,
            previous,
            source_ref: Some(source_ref),
            status,
        });
    }
    // Observed owned copies are authoritative. Remembered copies are considered
    // only inside this complete coverage window. Never touch another route.
    for (key, prior) in tracked {
        if !seen.contains(key) && key.starts_with(&prefix) && intersects(&prior.mirror.span, window)
        {
            remote.entry(key.clone()).or_insert_with(|| prior.clone());
        }
    }
    for prior in remote.into_values() {
        changes.push(Change {
            action: Action::Remove,
            mirror: prior.mirror,
            previous: Some(prior.receipt),
            source_ref: None,
            status: "Source no longer occupies this interval".into(),
        });
    }
    Ok(changes)
}
