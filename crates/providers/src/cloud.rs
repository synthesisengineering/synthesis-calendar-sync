use crate::http::{Api, Reply, check_receipt, field, send};
use crate::{Audience, Calendar, Event, Mirror, ProviderKind, Receipt, Span, Window};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use url::Url;
use uuid::Uuid;

const PROPERTY: &str =
    "String {968abf35-1da6-47b7-b85a-d1d680e78564} Name SynthesisCalendarSyncKey";
const GOOGLE_KEY: &str = "scsMirrorKey";
pub(super) const PREFER: &str = "IdType=\"ImmutableId\", outlook.timezone=\"UTC\"";

pub(super) fn get(api: &Api, url: Url) -> Result<Reply> {
    let mut req = api.request(Method::GET, url)?;
    if api.kind == ProviderKind::Outlook {
        req = req.header("Prefer", PREFER);
    }
    send(req)
}

fn pages(api: &Api, first: Url) -> Result<Vec<Value>> {
    Ok(page_set(api, first, false)?.0)
}

#[derive(Debug)]
struct UnsupportedView;
impl std::fmt::Display for UnsupportedView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This calendar does not support the requested view.")
    }
}
impl std::error::Error for UnsupportedView {}

// A change cursor becomes usable only after the final page. The partial
// collection and all its cursors die together on an error.
fn page_set(api: &Api, first: Url, delta: bool) -> Result<(Vec<Value>, Option<String>)> {
    let mut continuation = None;
    let mut rows = Vec::new();
    let mut next = first.clone();
    let mut seen = HashSet::new();
    loop {
        ensure!(
            seen.insert(next.clone()),
            "Provider repeated a pagination cursor"
        );
        let reply = get(api, next)?;
        if matches!(reply.status.as_u16(), 400 | 405 | 501)
            && (delta
                || first
                    .query_pairs()
                    .any(|(k, v)| k == "$expand" && v.contains("attachments(")))
        {
            return Err(UnsupportedView.into());
        }
        if reply.status == StatusCode::GONE {
            anyhow::bail!("Calendar cursor expired.");
        }
        let data = reply.json()?;
        let google = api.kind == ProviderKind::Google;
        let name = if google { "items" } else { "value" };
        for row in data[name]
            .as_array()
            .context("Incomplete calendar listing")?
        {
            rows.push(row.clone());
        }
        next = if google {
            match data.get("nextPageToken") {
                None => {
                    continuation = data["nextSyncToken"]
                        .as_str()
                        .filter(|s| valid_token(s))
                        .map(str::to_owned);
                    break;
                }
                Some(value) => {
                    let token = value
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .context("Invalid calendar page token")?;
                    let mut url = first.clone();
                    url.query_pairs_mut().append_pair("pageToken", token);
                    url
                }
            }
        } else {
            match data.get("@odata.nextLink") {
                None => {
                    if delta {
                        let link = field(&data, "@odata.deltaLink")?;
                        check_graph_link(api, &first, link, "$deltatoken")?;
                        continuation = Some(link.to_owned());
                    }
                    break;
                }
                Some(value) if delta => check_graph_link(
                    api,
                    &first,
                    value.as_str().context("Invalid changes page.")?,
                    "$skiptoken",
                )?,
                Some(value) => Url::parse(
                    value
                        .as_str()
                        .context("Invalid calendar continuation URL")?,
                )?,
            }
        };
        api.trusted(&next)?;
    }
    Ok((rows, continuation))
}
fn valid_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 * 1024 && !s.chars().any(char::is_control)
}
fn check_graph_link(api: &Api, base: &Url, raw: &str, token: &str) -> Result<Url> {
    ensure!(valid_token(raw), "Invalid changes link.");
    let url = Url::parse(raw).context("Invalid changes link.")?;
    api.trusted(&url)?;
    ensure!(
        url.path() == base.path()
            && url
                .query_pairs()
                .any(|(key, value)| key.eq_ignore_ascii_case(token) && valid_token(&value)),
        "The change link belongs to another calendar."
    );
    Ok(url)
}

fn individual_google_audience(api: &Api, id: &str) -> Result<Audience> {
    let url = api.endpoint(&["calendars", id, "acl"])?;
    let mut readers = BTreeSet::new();
    for row in pages(api, url)? {
        match field(&row, "role")? {
            "none" | "freeBusyReader" => continue,
            "owner" | "writer" | "writerWithoutPrivateAccess" | "reader" => (),
            _ => return Ok(Audience::Unknown),
        }
        let scope = &row["scope"];
        if scope["type"] != "user" {
            return Ok(Audience::Unknown);
        }
        readers.insert(field(scope, "value")?.to_lowercase());
    }
    Ok(audience(readers))
}

fn individual_graph_audience(api: &Api, id: &str, owner: &str, me: &Value) -> Result<Audience> {
    let owner = owner.to_lowercase();
    if owner.is_empty()
        || !["mail", "userPrincipalName"]
            .iter()
            .filter_map(|k| me[*k].as_str())
            .any(|s| s.eq_ignore_ascii_case(&owner))
    {
        return Ok(Audience::Unknown);
    }
    let mut readers = BTreeSet::from([owner]);
    for row in pages(
        api,
        api.endpoint(&["me", "calendars", id, "calendarPermissions"])?,
    )? {
        match field(&row, "role")? {
            "none" | "freeBusyRead" => continue,
            "limitedRead"
            | "read"
            | "write"
            | "delegateWithPrivateEventAccess"
            | "delegateWithoutPrivateEventAccess" => (),
            _ => return Ok(Audience::Unknown),
        }
        let Some(address) = row["emailAddress"]["address"].as_str() else {
            return Ok(Audience::Unknown);
        };
        // A mail-enabled group or anonymous/default permission is not a named reader.
        let mut url = api.endpoint(&["users", address])?;
        url.query_pairs_mut()
            .append_pair("$select", "id,mail,userPrincipalName");
        let person = get(api, url)?.json()?;
        if !["mail", "userPrincipalName"]
            .iter()
            .filter_map(|k| person[*k].as_str())
            .any(|mail| mail.eq_ignore_ascii_case(address))
            || field(&person, "id").is_err()
        {
            return Ok(Audience::Unknown);
        }
        readers.insert(address.to_lowercase());
    }
    Ok(audience(readers))
}

fn audience(readers: BTreeSet<String>) -> Audience {
    if readers.is_empty() {
        Audience::Unknown
    } else {
        Audience::Readers(readers.into_iter().collect())
    }
}

pub fn calendars(api: &Api, kind: ProviderKind) -> Result<Vec<Calendar>> {
    let google = kind == ProviderKind::Google;
    let mut url = if google {
        api.endpoint(&["users", "me", "calendarList"])?
    } else {
        api.endpoint(&["me", "calendars"])?
    };
    if google {
        url.query_pairs_mut()
            .extend_pairs([("minAccessRole", "reader"), ("showHidden", "true")]);
    }
    let me = if google {
        Value::Null
    } else {
        let mut url = api.endpoint(&["me"])?;
        url.query_pairs_mut()
            .append_pair("$select", "mail,userPrincipalName");
        get(api, url).and_then(|r| r.json()).unwrap_or_default()
    };
    let mut calendars = Vec::new();
    for row in pages(api, url)? {
        let id = field(&row, "id")?.to_owned();
        let (name, writable, readers) = if google {
            let role = field(&row, "accessRole")?;
            (
                field(&row, "summary")?,
                matches!(role, "owner" | "writer" | "writerWithoutPrivateAccess"),
                individual_google_audience(api, &id),
            )
        } else {
            (
                field(&row, "name")?,
                row["canEdit"].as_bool().unwrap_or(false),
                individual_graph_audience(
                    api,
                    &id,
                    row["owner"]["address"].as_str().unwrap_or(""),
                    &me,
                ),
            )
        };
        calendars.push(Calendar {
            id,
            name: name.into(),
            writable,
            audience: readers.unwrap_or(Audience::Unknown),
        });
    }
    Ok(calendars)
}

fn owner_expansion(url: &mut Url) {
    // Fetch file names and types only. Never fetch attachment bodies.
    url.query_pairs_mut().append_pair("$expand",&format!("singleValueExtendedProperties($filter=id eq '{PROPERTY}'),attachments($select=id,name,contentType)"));
}

fn expanded(url: &mut Url) {
    url.query_pairs_mut().append_pair(
        "$expand",
        &format!("singleValueExtendedProperties($filter=id eq '{PROPERTY}')"),
    );
}

pub(super) fn collection(
    api: &Api,
    kind: ProviderKind,
    calendar: &str,
    resource: &str,
) -> Result<Url> {
    if kind == ProviderKind::Google {
        api.endpoint(&["calendars", calendar, resource])
    } else {
        api.endpoint(&["me", "calendars", calendar, resource])
    }
}

pub(super) fn event_url(api: &Api, kind: ProviderKind, calendar: &str, id: &str) -> Result<Url> {
    if kind == ProviderKind::Google {
        api.endpoint(&["calendars", calendar, "events", id])
    } else {
        api.endpoint(&["me", "calendars", calendar, "events", id])
    }
}

pub fn events(api: &Api, kind: ProviderKind, calendar: &str, w: &Window) -> Result<Vec<Event>> {
    event_rows(api, kind, calendar, w)?
        .iter()
        .map(|v| event(v, kind))
        .collect()
}
pub(super) fn event_rows(
    api: &Api,
    kind: ProviderKind,
    calendar: &str,
    w: &Window,
) -> Result<Vec<Value>> {
    Ok(full_view(api, kind, calendar, w, false)?.0)
}

fn full_view(
    api: &Api,
    kind: ProviderKind,
    calendar: &str,
    w: &Window,
    metadata: bool,
) -> Result<(Vec<Value>, Option<String>)> {
    let mut url = collection(
        api,
        kind,
        calendar,
        if kind == ProviderKind::Google {
            "events"
        } else {
            "calendarView"
        },
    )?;
    let (start, end) = (w.start.to_rfc3339(), w.end.to_rfc3339());
    if kind == ProviderKind::Google {
        url.query_pairs_mut().extend_pairs([
            ("timeMin", start.as_str()),
            ("timeMax", end.as_str()),
            ("singleEvents", "true"),
            ("showDeleted", "false"),
            ("maxResults", "2500"),
        ]);
    } else {
        url.query_pairs_mut().extend_pairs([
            ("startDateTime", start.as_str()),
            ("endDateTime", end.as_str()),
            ("$top", "250"),
        ]);
        if metadata {
            owner_expansion(&mut url);
        } else {
            expanded(&mut url);
        }
    }
    let (rows, token) = page_set(api, url, false)?;
    let mut result = Vec::new();
    for raw in rows {
        if raw["status"] == "cancelled" || raw["isCancelled"] == true {
            continue;
        }
        result.push(raw);
    }
    Ok((result, token))
}

// Standalone owner refreshes consult the change feed *after* reading the
// complete calendar. It can disprove a snapshot, never authorize a removal.
// No cursor or feed row crosses into sync, review, migration or account state.
fn changes(
    api: &Api,
    calendar: &str,
    w: &Window,
    prior: Option<&str>,
) -> Result<(Vec<Value>, Option<String>)> {
    let url = if api.kind == ProviderKind::Google {
        let token = prior
            .filter(|s| valid_token(s))
            .context("Invalid calendar cursor.")?;
        let mut url = collection(api, api.kind, calendar, "events")?;
        url.query_pairs_mut().extend_pairs([
            ("singleEvents", "true"),
            ("showDeleted", "true"),
            ("maxResults", "2500"),
            ("syncToken", token),
        ]);
        url
    } else {
        let mut url = api.endpoint(&["me", "calendars", calendar, "calendarView", "delta"])?;
        if let Some(link) = prior {
            check_graph_link(api, &url, link, "$deltatoken")?
        } else {
            url.query_pairs_mut()
                .append_pair("startDateTime", &w.start.to_rfc3339())
                .append_pair("endDateTime", &w.end.to_rfc3339());
            url
        }
    };
    // Each service is responsible for its own cursor query. No user-supplied
    // URL can change the origin or calendar path.
    let (changes, next) = page_set(api, url, true)?;
    ensure!(next.is_some(), "Change feed did not issue a final cursor.");
    Ok((changes, next))
}
fn feed_disagrees(rows: &[Value], feed: &[Value], kind: ProviderKind, w: &Window) -> Result<bool> {
    let view = rows
        .iter()
        .map(|v| Ok((field(v, "id")?, v)))
        .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
    for changed in feed {
        let id = field(changed, "id")?;
        let current = view.get(id);
        if changed.get("@removed").is_some()
            || changed["status"] == "cancelled"
            || changed["isCancelled"] == true
        {
            if current.is_some() {
                return Ok(true);
            }
            continue;
        }
        let tag = if kind == ProviderKind::Google {
            "etag"
        } else {
            "@odata.etag"
        };
        if let Some(row) = current {
            if row[tag] != changed[tag] || !changed[tag].is_string() {
                return Ok(true);
            }
        } else {
            let range = span(changed, kind == ProviderKind::Google)?.window();
            if range.start < w.end && range.end > w.start {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(super) fn owner_rows(
    api: &Api,
    calendar: &str,
    w: &Window,
    tracking: bool,
    prior: Option<&str>,
) -> Result<(Vec<Value>, Option<String>)> {
    let full = || match full_view(api, api.kind, calendar, w, true) {
        Err(e) if e.is::<UnsupportedView>() => full_view(api, api.kind, calendar, w, false),
        other => other,
    };
    let (rows, token) = full()?;
    if !tracking {
        return Ok((rows, None));
    }
    if api.kind == ProviderKind::Google && prior.is_none() {
        return Ok((rows, token));
    }
    match changes(api, calendar, w, prior) {
        Ok((feed, next)) if matches!(feed_disagrees(&rows, &feed, api.kind, w), Ok(false)) => {
            Ok((rows, next))
        }
        Err(err) if prior.is_none() && err.is::<UnsupportedView>() => Ok((rows, None)),
        // Expiry, interrupted pagination, malformed continuations and changes
        // that raced the full read all discard the cursor. Build from page one.
        _ => full(),
    }
}

fn zone(name: &str) -> Result<chrono_tz::Tz> {
    name.parse()
        .or_else(|_| windows_zones::iana(name).unwrap_or("").parse())
        .context("Unsupported calendar time zone")
}

fn instant(value: &Value) -> Result<DateTime<Utc>> {
    let text = field(value, "dateTime")?;
    if let Ok(date) = DateTime::parse_from_rfc3339(text) {
        return Ok(date.with_timezone(&Utc));
    }
    let clock = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")?;
    Ok(zone(field(value, "timeZone")?)?
        .from_local_datetime(&clock)
        .single()
        .context("Ambiguous calendar time; retaining the prior snapshot")?
        .with_timezone(&Utc))
}

fn span(v: &Value, google: bool) -> Result<Span> {
    let (start, end) = (&v["start"], &v["end"]);
    if google && start.get("date").is_some() {
        return Ok(Span::AllDay {
            start: field(start, "date")?.parse()?,
            end: field(end, "date")?.parse()?,
        });
    }
    if !google && v["isAllDay"] == true {
        // An all-day Graph event remains a civil date in its original zone,
        // even when the caller requested the associated instants in UTC.
        let date = |val: &Value, original_zone: &str| -> Result<NaiveDate> {
            let orig = v[original_zone].as_str().unwrap_or(field(val, "timeZone")?);
            Ok(instant(val)?.with_timezone(&zone(orig)?).date_naive())
        };
        return Ok(Span::AllDay {
            start: date(start, "originalStartTimeZone")?,
            end: date(end, "originalEndTimeZone")?,
        });
    }
    Ok(Span::Timed {
        start: instant(start)?,
        end: instant(end)?,
    })
}

fn marker(v: &Value, google: bool) -> Option<String> {
    if google {
        let private = &v["extendedProperties"]["private"];
        if private.get("scsAgenda").is_some() {
            return Some("agenda-output".into());
        }
        if private
            .as_object()
            .is_some_and(|fields| fields.keys().any(|name| name.starts_with("scsOccurrence")))
        {
            return Some("paired-output".into());
        }
        if let Some(key) = private.get(GOOGLE_KEY) {
            return Some(key.as_str().unwrap_or("invalid-marker").to_owned());
        }
        // The private field may have been stripped in a copy or export.
        // Digest-shaped IDs are negative evidence only, never edit authority.
        if v["id"].as_str().is_some_and(|id| {
            let suffix = if id.len() == 67 {
                id.strip_prefix("5c5").unwrap_or_default()
            } else {
                id
            };
            suffix.len() == 64 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        }) {
            return Some("suspect-output".into());
        }
        return None;
    }
    v["singleValueExtendedProperties"]
        .as_array()?
        .iter()
        .find(|row| {
            row["id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(PROPERTY))
        })
        .map(|row| row["value"].as_str().unwrap_or("invalid-marker").to_owned())
}

pub(super) fn note(v: &Value, google: bool) -> String {
    if google {
        return v["description"].as_str().unwrap_or("").to_owned();
    }
    let Some(body) = v["body"]["content"].as_str() else {
        return v["bodyPreview"].as_str().unwrap_or("").to_owned();
    };
    if !v["body"]["contentType"]
        .as_str()
        .is_some_and(|v| v.eq_ignore_ascii_case("html"))
    {
        return body.to_owned();
    }
    // Graph can wrap a plain-text note in HTML. Ignore the head and tags,
    // then accept only an exact marker and digest from the remaining text.
    let lower = body.to_ascii_lowercase();
    let content = lower
        .find("<body")
        .and_then(|o| lower[o..].find('>').map(|n| o + n + 1))
        .unwrap_or(0);
    let mut text = String::new();
    let mut rest = &body[content..];
    while let Some((prefix, tag)) = rest.split_once('<') {
        text.push_str(prefix);
        let Some((tag, tail)) = tag.split_once('>') else {
            return String::new();
        };
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if ["body", "div", "p", "br", "li", "tr", "table"]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n))
        {
            text.push(' ');
        }
        rest = tail;
    }
    text.push_str(rest);
    text.replace("&nbsp;", " ")
}

fn editor_url(v: &Value, google: bool) -> Option<String> {
    let url = Url::parse(v[if google { "htmlLink" } else { "webLink" }].as_str()?).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let path = url.path();
    let valid = if google {
        matches!(
            url.host_str(),
            Some("calendar.google.com" | "www.google.com")
        ) && path.starts_with("/calendar/")
    } else {
        matches!(
            url.host_str(),
            Some("outlook.office.com" | "outlook.office365.com" | "outlook.live.com")
        ) && (path.starts_with("/owa/") || path.starts_with("/calendar/"))
    };
    valid.then(|| url.to_string())
}

fn safe_original(v: &Value, google: bool) -> bool {
    let marked = if google {
        v["extendedProperties"]["private"].get(GOOGLE_KEY).is_some()
    } else {
        v["singleValueExtendedProperties"]
            .as_array()
            .is_some_and(|p| {
                p.iter().any(|e| {
                    e["id"]
                        .as_str()
                        .is_some_and(|id| id.eq_ignore_ascii_case(PROPERTY))
                })
            })
    };
    clean_shape(v)
        && !marked
        && marker(v, google).is_none()
        && !v[if google { "iCalUID" } else { "iCalUId" }]
            .as_str()
            .is_some_and(|uid| uid.to_ascii_lowercase().ends_with("@agenda.invalid"))
        && !note(v, google).contains(crate::MOBILE_PREFIX)
        && if google {
            v["organizer"]["self"] == true
                && v["locked"] != true
                && v.get("eventType").is_none_or(|t| t == "default")
                && v["status"] != "cancelled"
        } else {
            v["isOrganizer"] == true
                && v["type"] == "singleInstance"
                && v["isCancelled"] != true
                && v["attendees"].as_array().is_some_and(Vec::is_empty)
        }
}

pub(super) fn event(v: &Value, kind: ProviderKind) -> Result<Event> {
    let google = kind == ProviderKind::Google;
    let remote_id = field(v, "id")?.to_owned();
    let series = v[if google {
        "recurringEventId"
    } else {
        "seriesMasterId"
    }]
    .as_str();
    let id = if let Some(series) = series {
        let original = if google {
            let value = &v["originalStartTime"];
            if let Some(date) = value["date"].as_str() {
                date.to_owned()
            } else {
                instant(value)?.to_rfc3339()
            }
        } else {
            DateTime::parse_from_rfc3339(field(v, "originalStart")?)?
                .with_timezone(&Utc)
                .to_rfc3339()
        };
        serde_json::to_string(&[series, &original])?
    } else {
        remote_id.clone()
    };
    let declined = if google {
        v["attendees"].as_array().is_some_and(|a| {
            a.iter()
                .any(|r| r["self"] == true && r["responseStatus"] == "declined")
        })
    } else {
        v["responseStatus"]["response"] == "declined"
    };
    let organizer = if google {
        v["organizer"]["email"].as_str()
    } else {
        v["organizer"]["emailAddress"]["address"].as_str()
    };
    let creator = if google {
        v["creator"]["email"].as_str()
    } else {
        None
    };
    let response = if google {
        v["attendees"]
            .as_array()
            .and_then(|people| people.iter().find(|person| person["self"] == true))
            .and_then(|p| p["responseStatus"].as_str())
    } else {
        v["responseStatus"]["response"].as_str()
    };
    let invitation = organizer.is_some()
        && v["attendees"]
            .as_array()
            .is_some_and(|people| !people.is_empty())
        && (v["organizer"]["self"] == true
            || v["isOrganizer"] == true
            || response.is_some_and(|status| {
                matches!(status, "accepted" | "tentative" | "tentativelyAccepted")
            }));
    let manual = google
        && (matches!(v["eventType"].as_str(), Some("focusTime" | "outOfOffice"))
            || (v["organizer"]["self"] == true
                && v["creator"]["self"] == false
                && creator.is_some()
                && organizer.is_some()
                && creator != organizer));
    Ok(Event {
        evidence: crate::Evidence {
            organizer: organizer.map(str::to_owned),
            creator: creator.map(str::to_owned),
            response: response.map(str::to_owned),
            invitation,
            manual,
            altered: marker(v, google).is_some() && !mirror_shape(v, google),
        },
        id,
        remote_id,
        ical_uid: v[if google { "iCalUID" } else { "iCalUId" }]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        mobile_link: crate::mobile_digest(&note(v, google), marker(v, google).as_deref()),
        open_url: editor_url(v, google),
        can_rename: safe_original(v, google),
        span: span(v, google)?,
        title: v[if google { "summary" } else { "subject" }]
            .as_str()
            .unwrap_or("")
            .to_owned(),
        notes: v[if google { "description" } else { "bodyPreview" }]
            .as_str()
            .unwrap_or("")
            .to_owned(),
        free: if google {
            v["transparency"] == "transparent" || v["eventType"] == "workingLocation"
        } else {
            v["showAs"] == "free" || v["showAs"] == "workingElsewhere"
        },
        declined,
        mirror_key: marker(v, google),
        etag: v[if google { "etag" } else { "@odata.etag" }]
            .as_str()
            .map(str::to_owned),
    })
}

pub(super) fn stamps(span: &Span, google: bool) -> (Value, Value) {
    match span {
        Span::Timed { start, end } => {
            let time = |v: &DateTime<Utc>| {
                if google {
                    json!({"dateTime":v.to_rfc3339()})
                } else {
                    json!({"dateTime":v.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),"timeZone":"UTC"})
                }
            };
            (time(start), time(end))
        }
        Span::AllDay { start, end } => {
            let date = |v: &NaiveDate| {
                if google {
                    json!({"date":v.to_string()})
                } else {
                    json!({"dateTime":format!("{v}T00:00:00"),"timeZone":"UTC"})
                }
            };
            (date(start), date(end))
        }
    }
}

fn payload(m: &Mirror, google: bool, create: bool) -> Value {
    let (start, end) = stamps(&m.span, google);
    if google {
        let mut v = json!({"summary":m.title,"start":start,"end":end,"transparency":"opaque","visibility":"default",
            "reminders":{"useDefault":false},"extendedProperties":{"private":{GOOGLE_KEY:&m.key}}});
        if m.title == "Busy" && m.key.starts_with("scs2-") {
            v["visibility"] = json!("private");
        }
        if create {
            v["id"] = json!(format!("{:x}", Sha256::digest(m.key.as_bytes())));
        }
        return v;
    }
    let mut v = json!({"subject":m.title,"start":start,"end":end,"showAs":"busy","sensitivity":"normal",
         "isReminderOn":false,"isAllDay":matches!(m.span,Span::AllDay{..})});
    if m.title == "Busy" && m.key.starts_with("scs2-") {
        v["sensitivity"] = json!("private");
    }
    if create {
        v["singleValueExtendedProperties"] = json!([{"id":PROPERTY,"value":m.key}]);
        v["transactionId"] =
            json!(Uuid::new_v5(&Uuid::NAMESPACE_URL, m.key.as_bytes()).to_string());
    }
    v
}

/// In-memory destination for invented calendars. No credentials or HTTP client.
/// Exercise the production Google encoder and decoder, including update semantics.
#[derive(Default)]
pub struct SimulatedGoogleCalendar {
    records: std::collections::BTreeMap<String, Value>,
}

impl SimulatedGoogleCalendar {
    pub fn put(&mut self, mirror: &Mirror) -> Result<()> {
        ensure!(
            crate::valid_key(&mirror.key)
                && crate::TITLES.contains(&mirror.title.as_str())
                && mirror.mobile_link.is_none(),
            "Unsafe demo event"
        );
        mirror.span.validate()?;
        let existing = self.records.get(&mirror.key);
        let mut stored = payload(mirror, true, existing.is_none());
        if let Some(previous) = existing {
            stored["id"] = previous["id"].clone();
        }
        let read = event(&stored, ProviderKind::Google)?;
        ensure!(
            !read.free
                && read.notes.is_empty()
                && read.title == mirror.title
                && read.span == mirror.span
                && read.mirror_key.as_deref() == Some(mirror.key.as_str()),
            "Google demo failed destination verification"
        );
        self.records.insert(mirror.key.clone(), stored);
        Ok(())
    }

    pub fn stored(&self) -> impl Iterator<Item = &Value> {
        self.records.values()
    }

    pub fn read(&self, can_read_titles: bool) -> Result<Vec<Event>> {
        self.stored()
            .map(|record| {
                let mut row = event(record, ProviderKind::Google)?;
                if !can_read_titles {
                    row.title = "Busy".into();
                    row.mirror_key = None;
                    row.id.clear();
                    row.remote_id.clear();
                }
                Ok(row)
            })
            .collect()
    }
}

fn receipt(v: &Value, google: bool, fallback: Option<&str>) -> Result<Receipt> {
    let value = Receipt {
        id: field(v, "id")?.to_owned(),
        etag: v[if google { "etag" } else { "@odata.etag" }]
            .as_str()
            .or(fallback)
            .context("No version for the remote mirror")?
            .into(),
    };
    check_receipt(&value)?;
    Ok(value)
}

fn mirror_shape(v: &Value, google: bool) -> bool {
    let marker = marker(v, google);
    let modern = marker.as_deref().is_some_and(|k| k.starts_with("scs2-"));
    let notes = note(v, google);
    let busy = v[if google { "summary" } else { "subject" }] == "Busy";
    clean_shape(v)
        && (notes.trim().is_empty()
            || (!modern && crate::mobile_digest(&notes, marker.as_deref()).is_some()))
        && v["attachments"].as_array().is_none_or(Vec::is_empty)
        && v["hasAttachments"] != true
        && v["location"].as_str().is_none_or(str::is_empty)
        && v["location"]["displayName"]
            .as_str()
            .is_none_or(str::is_empty)
        && v["categories"].as_array().is_none_or(Vec::is_empty)
        && v["reminders"]["useDefault"] != true
        && v["reminders"]["overrides"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && v["isReminderOn"] != true
        && (!modern
            || if google {
                v["organizer"]["self"] != false
                    && v["creator"]["self"] != false
                    && v["transparency"] != "transparent"
                    && (!busy || v["visibility"] == "private")
                    && marker
                        .is_some_and(|k| v["id"] == format!("{:x}", Sha256::digest(k.as_bytes())))
            } else {
                v["isOrganizer"] != false
                    && v["showAs"] == "busy"
                    && (!busy || v["sensitivity"] == "private")
            })
}
fn mutation_safe(v: &Value, google: bool, key: &str) -> Result<()> {
    ensure!(
        !key.starts_with("scs2-") || mirror_shape(v, google),
        "A mirror changed outside sync. Review it before writing"
    );
    ensure!(
        marker(v, google).as_deref() == Some(key),
        "Target no longer identifies as this route’s mirror"
    );
    ensure!(
        clean_shape(v),
        "Target now contains meeting or recurrence data; preserving it"
    );
    Ok(())
}

fn clean_shape(v: &Value) -> bool {
    v.get("attendees")
        .is_none_or(|a| a.as_array().is_some_and(Vec::is_empty))
        && v.get("attendeesOmitted").is_none_or(|flag| flag == false)
        && v["recurrence"].is_null()
        && v["seriesMasterId"].is_null()
        && v["recurringEventId"].is_null()
        && v.get("isOnlineMeeting").is_none_or(|flag| flag == false)
        && v["conferenceData"].is_null()
        && v["onlineMeeting"].is_null()
}

pub(super) fn absent(api: &Api, kind: ProviderKind, cal: &str, id: &str) -> Result<bool> {
    let reply = get(api, event_url(api, kind, cal, id)?)?;
    if matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Ok(true);
    }
    let row = reply.json()?;
    ensure!(
        field(&row, "id")? == id,
        "Original lookup returned a different event"
    );
    Ok(row["status"] == "cancelled" || row["isCancelled"] == true)
}

pub(super) fn owner_existing(api: &Api, cal: &str, id: &str) -> Result<Option<Value>> {
    if api.kind == ProviderKind::Outlook {
        let mut url = event_url(api, api.kind, cal, id)?;
        owner_expansion(&mut url);
        let response = get(api, url)?;
        if !matches!(response.status.as_u16(), 400 | 405 | 501) {
            return existing_response(response);
        }
    }
    existing(api, api.kind, cal, id)
}

pub(super) fn existing(
    api: &Api,
    kind: ProviderKind,
    cal: &str,
    id: &str,
) -> Result<Option<Value>> {
    let mut url = event_url(api, kind, cal, id)?;
    if kind == ProviderKind::Outlook {
        expanded(&mut url);
    }
    existing_response(get(api, url)?)
}
fn existing_response(reply: Reply) -> Result<Option<Value>> {
    if matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Ok(None);
    }
    let v = reply.json()?;
    ensure!(
        v["status"] != "cancelled" && v["isCancelled"] != true,
        "The retained destination resource is cancelled; refresh before changing it"
    );
    Ok(Some(v))
}

fn lookup(api: &Api, kind: ProviderKind, cal: &str, key: &str) -> Result<Option<Value>> {
    let mut url = collection(api, kind, cal, "events")?;
    if kind == ProviderKind::Google {
        url.query_pairs_mut().extend_pairs([
            ("privateExtendedProperty", format!("{GOOGLE_KEY}={key}")),
            ("showDeleted", "false".into()),
        ]);
    } else {
        url.query_pairs_mut().append_pair(
        "$filter",
        &format!(
            "singleValueExtendedProperties/Any(ep: ep/id eq '{PROPERTY}' and ep/value eq '{key}')"
        ),
    );
        expanded(&mut url);
    }
    let mut rows = pages(api, url)?;
    ensure!(
        rows.len() <= 1,
        "Several destination items claim the same mirror identity"
    );
    Ok(rows.pop())
}

pub(super) fn lookup_owned(
    api: &Api,
    kind: ProviderKind,
    calendar: &str,
    key: &str,
    previous: Option<&Receipt>,
) -> Result<Option<Event>> {
    let row = match previous {
        Some(receipt) => existing(api, kind, calendar, &receipt.id)?,
        None => lookup(api, kind, calendar, key)?,
    };
    row.map(|row| {
        mutation_safe(&row, kind == ProviderKind::Google, key)?;
        if let Some(receipt) = previous {
            ensure!(
                row["id"] == receipt.id,
                "The provider returned a different resource"
            );
        }
        event(&row, kind)
    })
    .transpose()
}

fn update(
    api: &Api,
    kind: ProviderKind,
    cal: &str,
    mirror: &Mirror,
    row: Value,
    expected: Option<&Receipt>,
) -> Result<Receipt> {
    let google = kind == ProviderKind::Google;
    mutation_safe(&row, google, &mirror.key)?;
    let current = receipt(&row, google, None)?;
    if let Some(expected) = expected {
        ensure!(
            &current == expected,
            "The destination mirror changed independently; refresh before writing"
        );
    }
    ensure!(
        expected.is_some() || !mirror.key.starts_with("scs2-"),
        "An existing marker has no matching receipt. Review before writing"
    );
    let stored = event(&row, kind)?;
    if stored.title == mirror.title
        && stored.span == mirror.span
        && stored.mobile_link == mirror.mobile_link
        && !stored.free
    {
        return Ok(current);
    }
    let mut url = event_url(api, kind, cal, &current.id)?;
    if google {
        url.query_pairs_mut().append_pair("sendUpdates", "none");
    }
    let mut body = payload(mirror, google, false);
    if stored.mobile_link.is_some() && mirror.mobile_link.is_none() {
        if google {
            body["description"] = json!("");
        } else {
            body["body"] = json!({"contentType":"Text","content":""});
        }
    }
    let request = api
        .request(Method::PATCH, url)?
        .header("If-Match", &current.etag)
        .json(&body);
    let reply = api.send_mutation(request.header("Prefer", PREFER))?;
    receipt(&reply.json()?, google, reply.etag.as_deref())
}

pub fn put(
    api: &Api,
    kind: ProviderKind,
    cal: &str,
    mirror: &Mirror,
    previous: Option<&Receipt>,
) -> Result<Receipt> {
    let google = kind == ProviderKind::Google;
    if let Some(prev) = previous
        && let Some(row) = existing(api, kind, cal, &prev.id)?
    {
        return update(api, kind, cal, mirror, row, Some(prev));
    }
    ensure!(
        previous.is_none() || !mirror.key.starts_with("scs2-"),
        "A previous mirror disappeared. No replacement was created"
    );
    if let Some(row) = lookup(api, kind, cal, &mirror.key)? {
        return update(api, kind, cal, mirror, row, None);
    }
    let mut url = collection(api, kind, cal, "events")?;
    if google {
        url.query_pairs_mut().append_pair("sendUpdates", "none");
    }
    let mut body = payload(mirror, google, true);
    if let Some(old) = previous {
        // Some providers retain the deleted resource ID. A replacement must
        // have a fresh identity, while retries of this creation must agree.
        let incarnation = serde_json::to_string(&(&mirror.key, &old.id, &old.etag))?;
        if google {
            body["id"] = json!(format!("{:x}", Sha256::digest(incarnation.as_bytes())));
        } else {
            body["transactionId"] =
                json!(Uuid::new_v5(&Uuid::NAMESPACE_URL, incarnation.as_bytes()).to_string());
        }
    }
    let reply = api.send_mutation(
        api.request(Method::POST, url)?
            .header("Prefer", PREFER)
            .json(&body),
    )?;
    if reply.status == StatusCode::CONFLICT
        && let Some(row) = lookup(api, kind, cal, &mirror.key)?
    {
        return update(api, kind, cal, mirror, row, None);
    }
    receipt(&reply.json()?, google, reply.etag.as_deref())
}

pub fn redact(
    api: &Api,
    kind: ProviderKind,
    cal: &str,
    key: &str,
    previous: &Receipt,
) -> Result<Option<Receipt>> {
    let Some(row) = existing(api, kind, cal, &previous.id)? else {
        return Ok(None);
    };
    let google = kind == ProviderKind::Google;
    mutation_safe(&row, google, key)?;
    let current = receipt(&row, google, None)?;
    ensure!(
        current.id == previous.id && (!key.starts_with("scs2-") || &current == previous),
        "Calendar service returned a different destination item"
    );
    let label = if google { "summary" } else { "subject" };
    if row[label] == "Busy" {
        return Ok(Some(current));
    }
    let mut url = event_url(api, kind, cal, &current.id)?;
    if google {
        url.query_pairs_mut().append_pair("sendUpdates", "none");
    }
    let reply = api.send_mutation(
        api.request(Method::PATCH, url)?
            .header("If-Match", current.etag)
            .header("Prefer", PREFER)
            .json(&if !key.starts_with("scs2-") {
                json!({label:"Busy"})
            } else if google {
                json!({"summary":"Busy","visibility":"private"})
            } else {
                json!({"subject":"Busy","sensitivity":"private"})
            }),
    )?;
    if matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Ok(None);
    }
    Ok(Some(receipt(
        &reply.json()?,
        google,
        reply.etag.as_deref(),
    )?))
}

pub fn remove(
    api: &Api,
    kind: ProviderKind,
    cal: &str,
    key: &str,
    previous: &Receipt,
) -> Result<()> {
    let Some(row) = existing(api, kind, cal, &previous.id)? else {
        return Ok(());
    };
    let google = kind == ProviderKind::Google;
    mutation_safe(&row, google, key)?;
    ensure!(
        receipt(&row, google, None)? == *previous,
        "The destination mirror changed independently; refresh before deleting"
    );
    let mut url = event_url(api, kind, cal, &previous.id)?;
    if google {
        url.query_pairs_mut().append_pair("sendUpdates", "none");
    }
    let reply = api.send_mutation(
        api.request(Method::DELETE, url)?
            .header("If-Match", &previous.etag),
    )?;
    if !matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        reply.ok()?;
    }
    Ok(())
}

pub fn edit_original(
    api: &Api,
    kind: ProviderKind,
    calendar: &str,
    previous: &Receipt,
    title: &str,
) -> Result<Receipt> {
    let google = kind == ProviderKind::Google;
    let permission_url = if google {
        api.endpoint(&["users", "me", "calendarList", calendar])?
    } else {
        api.endpoint(&["me", "calendars", calendar])?
    };
    let access = get(api, permission_url)?.json()?;
    ensure!(
        access["id"] == calendar
            && if google {
                matches!(
                    access["accessRole"].as_str(),
                    Some("owner" | "writer" | "writerWithoutPrivateAccess")
                )
            } else {
                access["canEdit"] == true
            },
        "This calendar does not grant event editing"
    );
    let row = existing(api, kind, calendar, &previous.id)?
        .context("The original event no longer exists")?;
    ensure!(
        safe_original(&row, google),
        "Open the original in its calendar to edit this event"
    );
    let current = receipt(&row, google, None)?;
    ensure!(
        current == *previous,
        "The original changed; refresh it before saving"
    );
    let field = if google { "summary" } else { "subject" };
    if row[field] == title {
        return Ok(current);
    }
    let mut url = event_url(api, kind, calendar, &previous.id)?;
    if google {
        url.query_pairs_mut().append_pair("sendUpdates", "none");
    }
    let reply = api.send_mutation(
        api.request(Method::PATCH, url)?
            .header("If-Match", &current.etag)
            .header("Prefer", PREFER)
            .json(&json!({field:title})),
    )?;
    let changed = reply.json()?;
    ensure!(
        changed["id"] == previous.id && changed[field] == title,
        "The provider did not confirm the original title"
    );
    receipt(&changed, google, reply.etag.as_deref())
}
