//! Authenticated provider access for complete bounded snapshots and owned mirrors.
mod auth;
mod caldav;
mod cloud;
mod http;
#[cfg(test)]
mod tests;

use anyhow::{Result, ensure};
pub use auth::{authorize_readers, connect_icloud, connect_oauth, disconnect};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Google,
    Outlook,
    Icloud,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub provider: ProviderKind,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Audience {
    Unknown,
    /// Explicit, individually named title readers, including owners where available.
    Readers(Vec<String>),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Calendar {
    pub id: String,
    pub name: String,
    pub writable: bool,
    pub audience: Audience,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Span {
    Timed {
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    },
    AllDay {
        start: NaiveDate,
        end: NaiveDate,
    },
}

impl Span {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            match self {
                Self::Timed { start, end } => start < end,
                Self::AllDay { start, end } => start < end,
            },
            "Invalid event interval"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Window {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    /// Stable identity of this source occurrence, even after it moves.
    pub id: String,
    /// Provider object ID for conditional writes to previously owned mirrors.
    pub remote_id: String,
    #[serde(default)]
    pub ical_uid: Option<String>,
    /// Opaque correlation digest proven by this copy's provider ownership marker.
    #[serde(default)]
    pub mobile_link: Option<String>,
    /// Native provider editor, restricted to the calendar service's HTTPS addresses.
    #[serde(default)]
    pub open_url: Option<String>,
    /// The original's shape supports a rename. Save rechecks the account's write permission.
    #[serde(default)]
    pub can_rename: bool,
    pub title: String,
    pub notes: String,
    pub span: Span,
    pub free: bool,
    pub declined: bool,
    pub mirror_key: Option<String>,
    pub etag: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Mirror {
    pub key: String,
    pub title: String,
    pub span: Span,
    #[serde(default)]
    pub mobile_link: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    pub id: String,
    pub etag: String,
}

/// Keep provider writes constrained to the public vocabulary even if a caller
/// accidentally passes a source event title in place of its projection.
pub const TITLES: &[&str] = &[
    "Busy",
    "Family commitment",
    "Focus time",
    "Flexible",
    "Please ask before booking",
    "Ask if this time is needed",
    "May book over",
    "Family commitment — please ask before booking",
    "Focus time — may book over",
    "Flexible — ask if this time is needed",
];

fn valid_key(key: &str) -> bool {
    let fields: Vec<_> = key.split('-').collect();
    fields.len() == 3
        && fields[0] == "scs1"
        && fields[1].len() == 24
        && fields[2].len() == 32
        && fields[1..].iter().all(|s| {
            s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

const MOBILE_PREFIX: &str = "urn:synthesiswork:calendar-sync:v1:";

fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn mobile_note(m: &Mirror) -> Option<String> {
    m.mobile_link
        .as_ref()
        .map(|digest| format!("{MOBILE_PREFIX}{}:{digest}", m.key))
}

fn mobile_digest(note: &str, key: Option<&str>) -> Option<String> {
    let key = key.filter(|key| valid_key(key))?;
    let (claimed, digest) = note.trim().strip_prefix(MOBILE_PREFIX)?.split_once(':')?;
    (claimed == key && valid_digest(digest)).then(|| digest.to_owned())
}

pub struct Provider {
    api: http::Api,
    kind: ProviderKind,
}

impl Provider {
    pub fn open(account: &Account) -> Result<Self> {
        auth::open(account)
    }

    pub fn calendars(&self) -> Result<Vec<Calendar>> {
        match self.kind {
            ProviderKind::Icloud => caldav::calendars(&self.api),
            kind => cloud::calendars(&self.api, kind),
        }
    }

    pub fn events(&self, calendar_id: &str, window: &Window) -> Result<Vec<Event>> {
        ensure!(
            window.start < window.end,
            "The preview window has no duration"
        );
        let events = match self.kind {
            ProviderKind::Icloud => caldav::events(&self.api, calendar_id, window)?,
            kind => cloud::events(&self.api, kind, calendar_id, window)?,
        };
        let mut keys = std::collections::HashSet::new();
        for event in &events {
            event.span.validate()?;
            ensure!(
                keys.insert(&event.id),
                "The provider returned duplicate source identities"
            );
        }
        Ok(events)
    }

    pub fn put(
        &self,
        calendar_id: &str,
        mirror: &Mirror,
        previous: Option<&Receipt>,
    ) -> Result<Receipt> {
        ensure!(valid_key(&mirror.key), "Invalid mirror identity");
        ensure!(
            mirror.mobile_link.as_deref().is_none_or(valid_digest),
            "Invalid mobile correlation digest"
        );
        ensure!(
            TITLES.contains(&mirror.title.as_str()),
            "The proposed title is outside the privacy vocabulary"
        );
        mirror.span.validate()?;
        if let Some(receipt) = previous {
            http::check_receipt(receipt)?;
        }
        match self.kind {
            ProviderKind::Icloud => caldav::put(&self.api, calendar_id, mirror, previous),
            kind => cloud::put(&self.api, kind, calendar_id, mirror, previous),
        }
    }

    /// Downgrade an existing owned title using its current remote interval.
    /// Missing resources are never recreated by redaction.
    pub fn redact(
        &self,
        calendar_id: &str,
        key: &str,
        previous: &Receipt,
    ) -> Result<Option<Receipt>> {
        ensure!(valid_key(key), "Invalid mirror identity");
        http::check_receipt(previous)?;
        match self.kind {
            ProviderKind::Icloud => caldav::redact(&self.api, calendar_id, key, previous),
            kind => cloud::redact(&self.api, kind, calendar_id, key, previous),
        }
    }

    pub fn remove(&self, calendar_id: &str, key: &str, previous: &Receipt) -> Result<()> {
        ensure!(valid_key(key), "Invalid mirror identity");
        http::check_receipt(previous)?;
        match self.kind {
            ProviderKind::Icloud => caldav::remove(&self.api, calendar_id, key, previous),
            kind => cloud::remove(&self.api, kind, calendar_id, key, previous),
        }
    }

    /// Rename an original after checking its current calendar, ownership, revision and event shape.
    pub fn edit_original(
        &self,
        calendar_id: &str,
        previous: &Receipt,
        title: &str,
    ) -> Result<Receipt> {
        http::check_receipt(previous)?;
        ensure!(
            !title.trim().is_empty()
                && title.chars().count() <= 512
                && !title.chars().any(char::is_control),
            "Enter a single-line title of up to 512 characters"
        );
        match self.kind {
            ProviderKind::Icloud => caldav::edit_original(&self.api, calendar_id, previous, title),
            kind => cloud::edit_original(&self.api, kind, calendar_id, previous, title),
        }
    }
}
