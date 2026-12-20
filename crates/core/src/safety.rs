//! Occupancy, origin and authority are deliberately independent decisions.
use super::*;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};

pub const MAX_FRAGMENTS: usize = 32;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct MarkerSeed([u8; 32]);

impl std::fmt::Debug for MarkerSeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[protected]")
    }
}
impl MarkerSeed {
    pub(super) fn new() -> Result<Self> {
        let mut seed = [0u8; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| anyhow::anyhow!("Could not initialize private marker key"))?;
        Ok(Self(seed))
    }
    pub(super) fn sample() -> Self {
        Self([17; 32])
    }
    fn tag(&self, fields: &[&str], size: usize) -> String {
        use std::fmt::Write;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.0);
        let signature = hmac::sign(&key, fingerprint(fields).as_bytes());
        let mut result = String::with_capacity(size * 2);
        for byte in &signature.as_ref()[..size] {
            write!(&mut result, "{byte:02x}").unwrap();
        }
        result
    }
}

impl Route {
    pub fn protected(&self) -> bool {
        self.marker_seed.is_some()
    }
    pub fn prefix(&self) -> String {
        match &self.marker_seed {
            Some(key) => format!(
                "scs2-{}-",
                key.tag(
                    &[
                        "busy-route-v2",
                        &self.id,
                        &self.to.account,
                        &self.to.calendar
                    ],
                    12
                )
            ),
            None => format!("scs1-{}-", self.id),
        }
    }
    pub fn mirror_key(&self, event: &str) -> String {
        self.fragment_key(event, 0)
    }
    pub fn fragment_key(&self, event: &str, index: usize) -> String {
        let suffix = match &self.marker_seed {
            Some(key) => key.tag(
                &[
                    "busy-occurrence-v2",
                    &self.id,
                    &self.from.account,
                    &self.from.calendar,
                    &self.to.account,
                    &self.to.calendar,
                    event,
                    &index.to_string(),
                ],
                16,
            ),
            None => self.source_ref(event),
        };
        format!("{}{suffix}", self.prefix())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Original,
    Ambiguous,
    Output,
}

pub fn agenda_output(e: &Event) -> bool {
    e.ical_uid
        .as_deref()
        .is_some_and(|uid| uid.to_ascii_lowercase().ends_with("@agenda.invalid"))
        || e.mirror_key.as_deref() == Some("agenda-output")
        || e.notes
            .to_ascii_lowercase()
            .contains("x-synthesis-agenda:1")
}

pub fn origin(e: &Event) -> Origin {
    if e.mirror_key.is_some()
        || e.mobile_link.is_some()
        || agenda_output(e)
        || e.ical_uid.as_deref().is_some_and(|uid| {
            uid.to_ascii_lowercase()
                .ends_with("@calendar-sync.synthesiswork.org")
        })
        || e.remote_id
            .strip_prefix("5c5")
            .is_some_and(|rest| rest.len() == 64 && rest.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Origin::Output;
    }
    let note = e.notes.to_ascii_lowercase();
    if [
        "urn:synthesiswork:calendar-sync:",
        "x-synthesis-",
        "synthesis-calendar-sync",
        "event blocked with ",
        "blocked by notion",
        "source=blockedevent",
        "synced from ",
        "onecal.io/",
        "calendarbridge.com/",
        "reclaim.ai/",
        "scs1-",
        "scs2-",
    ]
    .iter()
    .any(|tag| note.contains(tag))
    {
        return Origin::Ambiguous;
    }
    if e.evidence.invitation || e.evidence.manual {
        return Origin::Original;
    }
    let title = e.title.trim();
    if matches!(
        title.to_ascii_lowercase().as_str(),
        "" | "busy"
            | "hold"
            | "reserved"
            | "blocked"
            | "private"
            | "private event"
            | "personal commitment"
            | "unavailable"
    ) || calendar_sync_providers::TITLES
        .iter()
        .any(|t| title.eq_ignore_ascii_case(t))
    {
        return Origin::Ambiguous;
    }
    Origin::Original
}

pub fn exact(t: &Tracked, e: &Event) -> bool {
    !e.evidence.altered
        && !e.free
        && !e.declined
        && !e.evidence.invitation
        && !e.evidence.manual
        && !t.receipt.id.is_empty()
        && !t.receipt.etag.is_empty()
        && e.remote_id == t.receipt.id
        && e.etag.as_ref() == Some(&t.receipt.etag)
        && e.mirror_key.as_ref() == Some(&t.mirror.key)
        && t.mirror.title == e.title
        && t.mirror.span == e.span
        && t.mirror.mobile_link == e.mobile_link
}

pub fn occupied(e: &Event) -> bool {
    !e.free && !e.declined && !agenda_output(e)
}

/// Floating dates cannot safely be sliced at a UTC instant. Preserve the
/// native representation and require explicit review for a mixed overlap.
pub fn gaps(span: &Span, occupied: &[Span]) -> Result<Vec<Span>> {
    span.validate()?;
    let mut parts = vec![span.clone()];
    for used in occupied {
        let mut next = Vec::new();
        for part in parts {
            if !part.overlaps(used) {
                next.push(part);
                continue;
            }
            match (part, used) {
                (Span::Timed { start, end }, Span::Timed { start: a, end: b }) => {
                    if start < *a {
                        next.push(Span::Timed { start, end: *a });
                    }
                    if *b < end {
                        next.push(Span::Timed { start: *b, end });
                    }
                }
                (Span::AllDay { start, end }, Span::AllDay { start: a, end: b }) => {
                    if start < *a {
                        next.push(Span::AllDay { start, end: *a });
                    }
                    if *b < end {
                        next.push(Span::AllDay { start: *b, end });
                    }
                }
                _ => anyhow::bail!("Review overlapping timed and all-day entries before syncing"),
            }
        }
        parts = next;
        if parts.is_empty() {
            break;
        }
    }
    ensure!(
        parts.len() <= MAX_FRAGMENTS,
        "An event would need too many fragments; review coverage"
    );
    Ok(parts)
}

pub(super) fn reconcile_inner(
    route: &Route,
    audience: &Audience,
    source: &[Event],
    destination: &[Event],
    tracked: &BTreeMap<String, Tracked>,
    window: &Window,
    classify: impl FnMut(&Event) -> Decision,
) -> Result<Vec<Change>> {
    ReviewHolds::default().reconcile(
        route,
        audience,
        source,
        destination,
        tracked,
        window,
        classify,
    )
}

/// Frozen keys cannot be reused, updated, adopted or removed by projection.
/// A destination exception applies only to its own contributing occurrence.
#[derive(Default)]
pub struct ReviewHolds {
    pub frozen: BTreeSet<String>,
    pub exceptions: BTreeMap<String, Vec<Span>>,
}

impl ReviewHolds {
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile(
        &self,
        route: &Route,
        audience: &Audience,
        source: &[Event],
        destination: &[Event],
        tracked: &BTreeMap<String, Tracked>,
        window: &Window,
        mut classify: impl FnMut(&Event) -> Decision,
    ) -> Result<Vec<Change>> {
        ensure!(
            route.protected(),
            "Restore the original marker key or review this direction before writing"
        );
        let prefix = route.prefix();
        let mut managed = BTreeMap::new();
        let mut busy = Vec::new();
        let mut seen = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for e in destination {
            e.span.validate()?;
            ensure!(
                !e.remote_id.is_empty() && ids.insert((&e.remote_id, &e.id)),
                "Repeated destination event"
            );
            if let Some(k) = e.mirror_key.as_ref().filter(|k| k.starts_with(&prefix)) {
                ensure!(
                    seen.insert(k),
                    "Duplicate ownership markers; review the destination before syncing"
                );
                if self.frozen.contains(k) {
                    ensure!(
                        tracked.contains_key(k),
                        "A frozen key needs its own receipt"
                    );
                    if occupied(e) {
                        busy.push(e.span.clone());
                    }
                    continue;
                }
                if let Some(t) = tracked.get(k) {
                    ensure!(
                        exact(t, e),
                        "An owned block changed independently. Review it before syncing"
                    );
                    managed.insert(k.clone(), t);
                    continue;
                }
            }
            if occupied(e) {
                busy.push(e.span.clone());
            }
        }
        for (key, t) in tracked {
            if !self.frozen.contains(key) && intersects(&t.mirror.span, window) {
                ensure!(
                    managed.contains_key(key),
                    "A block or its proof is missing. Review the destination before syncing"
                );
            }
        }
        let mut changes = Vec::new();
        let mut originals = BTreeSet::new();
        let mut eligible = Vec::new();
        for e in source {
            e.span.validate()?;
            ensure!(
                !e.id.is_empty() && originals.insert(&e.id),
                "Duplicate or missing source occurrence"
            );
            if !occupied(e) {
                continue;
            }
            if origin(e) != Origin::Original {
                // An edited source that now resembles a mirror must not induce a retirement.
                if !managed.is_empty() {
                    for index in 0..MAX_FRAGMENTS {
                        if let Some(t) = managed.remove(&route.fragment_key(&e.id, index)) {
                            busy.push(t.mirror.span.clone());
                        }
                    }
                }
                continue;
            }
            if !route.excluded.contains(&route.source_ref(&e.id)) {
                eligible.push(e);
            }
        }
        // A vanished contributor can still protect another commitment. Do not
        // propose a replacement on top of it or remove the last covering piece.
        // Keep its original receipt intact for a later, independently verified
        // retirement once no original needs that interval.
        if !managed.is_empty() {
            let current: BTreeSet<_> = eligible
                .iter()
                .flat_map(|e| (0..MAX_FRAGMENTS).map(move |n| route.fragment_key(&e.id, n)))
                .collect();
            managed.retain(|key, t| {
                if current.contains(key)
                    || !eligible.iter().any(|e| e.span.overlaps(&t.mirror.span))
                {
                    return true;
                }
                busy.push(t.mirror.span.clone());
                changes.push(Change {
                    action: Action::Keep,
                    mirror: t.mirror.clone(),
                    previous: Some(t.receipt.clone()),
                    source_ref: None,
                    status: "Shared coverage retained for review".into(),
                });
                false
            });
        }
        // Prefer a stable current contributor when two real meetings share time.
        eligible.sort_by_key(|e| !managed.contains_key(&route.mirror_key(&e.id)));
        for e in eligible {
            let parts = if let Some(excluded) = self.exceptions.get(&e.id) {
                let mut occupied_here = busy.clone();
                occupied_here.extend(excluded.iter().cloned());
                gaps(&e.span, &occupied_here)?
            } else {
                gaps(&e.span, &busy)?
            };
            if parts.is_empty() {
                continue;
            }
            let reference = route.source_ref(&e.id);
            let mut decision = classify(e);
            if let Some(value) = route.overrides.get(&reference) {
                let version = route.correction_versions.get(&reference);
                if version.is_some() && version != route.correction_version(e).as_ref() {
                    decision = Decision::unknown("Event changed. Review your correction.");
                } else if decision.category != Category::Unknown
                    || (version.is_some() && decision.status == "Uncertain classification")
                {
                    decision.category = *value;
                    decision.status = "Owner override".into();
                }
            }
            let mut keys = (0..MAX_FRAGMENTS)
                .map(|index| route.fragment_key(&e.id, index))
                .filter(|key| !self.frozen.contains(key));
            for span in parts {
                let key = keys.next().ok_or_else(|| {
                    anyhow::anyhow!("Review reserved fragments before adding time")
                })?;
                let previous = managed.remove(&key);
                ensure!(
                    previous.is_some() || (!seen.contains(&key) && !tracked.contains_key(&key)),
                    "A matching marker lacks independent evidence. Review this occurrence before syncing"
                );
                let mirror = Mirror {
                    key,
                    title: route.policy.title(decision.category, audience).into(),
                    span: span.clone(),
                    mobile_link: None,
                };
                let action = match previous {
                    Some(t) if t.mirror == mirror => Action::Keep,
                    Some(_) => Action::Update,
                    None => Action::Create,
                };
                changes.push(Change {
                    action,
                    mirror,
                    previous: previous.map(|t| t.receipt.clone()),
                    source_ref: Some(reference.clone()),
                    status: decision.status.clone(),
                });
                busy.push(span);
            }
        }
        for (_, t) in managed {
            changes.push(Change {
                action: Action::Remove,
                mirror: t.mirror.clone(),
                previous: Some(t.receipt.clone()),
                source_ref: None,
                status: "Source no longer occupies this interval".into(),
            });
        }
        Ok(changes)
    }
}
