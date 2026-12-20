//! Authenticated provider access for complete bounded snapshots and owned mirrors.
#[cfg(all(
    feature = "disposable-providers",
    feature = "google-coordination-pilot"
))]
compile_error!(
    "Choose either disposable-providers (all local) or google-coordination-pilot (Google coordination and local calendars), never both."
);
#[cfg(all(
    feature = "mac-app-store",
    any(
        feature = "disposable-providers",
        feature = "google-coordination-pilot"
    )
))]
compile_error!("The Mac App Store package must use the standalone provider runtime.");

/// Keep the Store build independent even when the login Keychain and home
/// directory also contain the direct edition.
pub const STORE_EDITION: bool = cfg!(feature = "mac-app-store");
pub const APP_ID: &str = if STORE_EDITION {
    "org.synthesiswork.SynthesisCalendar.mac"
} else {
    "org.synthesiswork.CalendarSync"
};
pub const GUEST_SERVICE: &str = if STORE_EDITION {
    "org.synthesiswork.SynthesisCalendar.mac.guest-search"
} else {
    "org.synthesiswork.calendar.guest-search"
};
pub fn profile_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from(
        "org",
        "Synthesis Work",
        if STORE_EDITION {
            "Calendar Store"
        } else {
            "Calendar Sync"
        },
    )
}

mod auth;
mod caldav;
mod cloud;
pub use cloud::SimulatedGoogleCalendar;
pub mod google_coordination;
mod http;
mod owner;
pub use owner::{OwnerCalendar, OwnerDraft, PreparedOwner};
#[cfg(test)]
mod tests;
mod vault;

use anyhow::{Result, ensure};
pub use auth::guest_directory;
pub use auth::{
    authorize_readers, authorize_writes, connect_icloud, connect_oauth, connect_viewer, disconnect,
    reconnect_calendar,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildMode {
    Standard,
    Disposable,
    GoogleCoordinationPilot,
}

pub const BUILD_MODE: BuildMode = if cfg!(feature = "disposable-providers") {
    BuildMode::Disposable
} else if cfg!(feature = "google-coordination-pilot") {
    BuildMode::GoogleCoordinationPilot
} else {
    BuildMode::Standard
};

impl BuildMode {
    pub const fn disposable_calendars(self) -> bool {
        matches!(self, Self::Disposable | Self::GoogleCoordinationPilot)
    }
}

/// Guard calendar credential operations before prompting, reading a vault or contacting a provider.
pub fn require_calendar_credentials() -> Result<()> {
    ensure!(
        !BUILD_MODE.disposable_calendars(),
        "This build uses invented calendars. Calendar sign-in and credential changes are disabled."
    );
    Ok(())
}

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
    pub fn window(&self) -> Window {
        match self {
            Self::Timed { start, end } => Window {
                start: *start,
                end: *end,
            },
            Self::AllDay { start, end } => Window {
                start: start.and_hms_opt(0, 0, 0).unwrap().and_utc(),
                end: end.and_hms_opt(0, 0, 0).unwrap().and_utc(),
            },
        }
    }
    pub fn overlaps(&self, other: &Self) -> bool {
        let a = self.window();
        let b = other.window();
        a.start < b.end && b.start < a.end
    }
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Evidence {
    pub organizer: Option<String>,
    pub response: Option<String>,
    pub creator: Option<String>,
    pub invitation: bool,
    pub manual: bool,
    pub altered: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    #[serde(default)]
    pub evidence: Evidence,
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
    "Ask first — family commitment",
    "May book over — focus time",
    "Ask if needed — flexible",
];

/// True only for an explicit provider response rejecting this particular guarded mutation.
pub fn definite_write_rejection(error: &anyhow::Error) -> bool {
    error.downcast_ref::<http::RejectedWrite>().is_some()
}

fn valid_key(key: &str) -> bool {
    let fields: Vec<_> = key.split('-').collect();
    fields.len() == 3
        && matches!(fields[0], "scs1" | "scs2")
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
        #[cfg(any(
            feature = "disposable-providers",
            feature = "google-coordination-pilot"
        ))]
        {
            // This opt-in acceptance build uses invented credentials and a literal loopback address.
            // Calendar access fails closed if the test service is absent.
            let port: u16 = std::env::var("SCS_DISPOSABLE_PORT")
                .map_err(|_| {
                    anyhow::anyhow!("This disposable build requires its local test server")
                })?
                .parse()?;
            ensure!(port != 0, "Set a valid test server port");
            let kind = account.provider;
            let (name, auth) = match kind {
                ProviderKind::Icloud => (
                    "icloud",
                    http::Auth::Basic("sample@example.invalid".into(), "disposable".into()),
                ),
                ProviderKind::Google => ("google", http::Auth::Bearer("disposable".into())),
                ProviderKind::Outlook => ("outlook", http::Auth::Bearer("disposable".into())),
            };
            let mut headers = reqwest::header::HeaderMap::new();
            if let Ok(device) = std::env::var("SCS_DISPOSABLE_WORKER") {
                headers.insert("x-fixture-device", device.parse()?);
            }
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .default_headers(headers)
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(std::time::Duration::from_secs(12))
                .build()?;
            let root = url::Url::parse(&format!("http://127.0.0.1:{port}/{name}/"))?;
            Ok(Self {
                kind,
                api: http::Api {
                    client,
                    root,
                    auth,
                    kind,
                    write_guard: None,
                },
            })
        }
        #[cfg(not(any(
            feature = "disposable-providers",
            feature = "google-coordination-pilot"
        )))]
        {
            auth::open(account)
        }
    }

    pub fn set_write_guard(&mut self, guard: std::rc::Rc<dyn Fn() -> Result<()>>) {
        self.api.write_guard = Some(guard);
    }

    /// Account identity returned by the signed-in provider, independent of this device's alias.
    pub fn account_identity(&self) -> Result<String> {
        match self.kind {
            ProviderKind::Icloud => caldav::principal(&self.api).map(|u| u.to_string()),
            _ => auth::identity(&self.api),
        }
    }

    /// Independently read a known provider object, or find a unique owned creation by marker.
    pub fn lookup_owned(
        &self,
        calendar_id: &str,
        key: &str,
        previous: Option<&Receipt>,
    ) -> Result<Option<Event>> {
        ensure!(valid_key(key), "Invalid mirror identity");
        if let Some(receipt) = previous {
            http::check_receipt(receipt)?;
        }
        match self.kind {
            ProviderKind::Icloud => caldav::lookup_owned(&self.api, calendar_id, key, previous),
            kind => cloud::lookup_owned(&self.api, kind, calendar_id, key, previous),
        }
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

    /// A full snapshot alone cannot establish a disappearance. Ask about the
    /// original provider identity directly, including cancellations and permissions.
    pub fn absent(&self, calendar: &str, id: &str) -> Result<bool> {
        ensure!(!id.is_empty(), "A source object identity is required");
        match self.kind {
            ProviderKind::Icloud => caldav::absent(&self.api, calendar, id),
            kind => cloud::absent(&self.api, kind, calendar, id),
        }
    }

    fn verify_gap(
        &self,
        calendar: &str,
        mirror: &Mirror,
        expected: Option<&Receipt>,
        after: bool,
    ) -> Result<()> {
        let window = mirror.span.window();
        let mut matches = 0;
        for event in self.events(calendar, &window)? {
            if event.mirror_key.as_deref() == Some(&mirror.key) {
                matches += 1;
                ensure!(
                    expected.is_some_and(|proof| proof.id == event.remote_id
                        && event.etag.as_ref() == Some(&proof.etag))
                        && !event.evidence.altered
                        && !event.free
                        && !event.declined,
                    "A destination marker is duplicated, edited, or missing its proof"
                );
                ensure!(
                    !after
                        || (event.title == mirror.title
                            && event.span == mirror.span
                            && event.mobile_link.is_none()),
                    "The destination copy differs from the requested private block"
                );
            } else if !event.free && !event.declined && event.span.overlaps(&mirror.span) {
                anyhow::bail!(
                    "The destination is already occupied. Refresh coverage before continuing"
                );
            }
        }
        ensure!(
            matches <= 1 && (!after || matches == 1),
            "The provider did not confirm exactly one busy block"
        );
        Ok(())
    }

    pub fn put(
        &self,
        calendar_id: &str,
        mirror: &Mirror,
        previous: Option<&Receipt>,
    ) -> Result<Receipt> {
        ensure!(valid_key(&mirror.key), "Invalid mirror identity");
        ensure!(
            mirror.mobile_link.is_none(),
            "Private markers cannot use visible notes"
        );
        ensure!(
            TITLES.contains(&mirror.title.as_str()),
            "The proposed title is outside the privacy vocabulary"
        );
        mirror.span.validate()?;
        if let Some(receipt) = previous {
            http::check_receipt(receipt)?;
        }
        let protected = mirror.key.starts_with("scs2-");
        if protected {
            self.verify_gap(calendar_id, mirror, previous, false)?;
        }
        let receipt = match self.kind {
            ProviderKind::Icloud => caldav::put(&self.api, calendar_id, mirror, previous),
            kind => cloud::put(&self.api, kind, calendar_id, mirror, previous),
        }?;
        if protected {
            self.verify_gap(calendar_id, mirror, Some(&receipt), true)?;
        }
        Ok(receipt)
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
        let changed = match self.kind {
            ProviderKind::Icloud => caldav::redact(&self.api, calendar_id, key, previous),
            kind => cloud::redact(&self.api, kind, calendar_id, key, previous),
        }?;
        if key.starts_with("scs2-")
            && let Some(proof) = changed.as_ref()
        {
            ensure!(
                self.lookup_owned(calendar_id, key, Some(proof))?
                    .is_some_and(|row| row.title == "Busy"
                        && !row.evidence.altered
                        && !row.free
                        && row.etag.as_ref() == Some(&proof.etag)),
                "The destination did not confirm private availability"
            );
        }
        Ok(changed)
    }

    pub fn remove(&self, calendar_id: &str, key: &str, previous: &Receipt) -> Result<()> {
        ensure!(valid_key(key), "Invalid mirror identity");
        http::check_receipt(previous)?;
        match self.kind {
            ProviderKind::Icloud => caldav::remove(&self.api, calendar_id, key, previous),
            kind => cloud::remove(&self.api, kind, calendar_id, key, previous),
        }?;
        if key.starts_with("scs2-") {
            ensure!(
                self.lookup_owned(calendar_id, key, Some(previous))?
                    .is_none()
                    && self.lookup_owned(calendar_id, key, None)?.is_none(),
                "Retirement needs independent readback"
            );
        }
        Ok(())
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
