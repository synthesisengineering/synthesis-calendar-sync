use crate::http::{Api, Auth, Reply, check_receipt, send};
use crate::{Audience, Calendar, Event, Mirror, Receipt, Span, Window};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use ical::{IcalParser, property::Property};
use reqwest::{Method, StatusCode};
use roxmltree::{Document, Node};
use std::io::Cursor;
use url::Url;

const D: &str = "DAV:";
const C: &str = "urn:ietf:params:xml:ns:caldav";
const MARK: &str = "X-SYNTHESIS-CALENDAR-SYNC";

fn tag(node: Node<'_, '_>, ns: &str, name: &str) -> bool {
    node.has_tag_name((ns, name))
}

fn child<'a>(node: Node<'a, 'a>, ns: &str, name: &str) -> Option<Node<'a, 'a>> {
    node.children().find(|v| tag(*v, ns, name))
}

fn success(node: Node<'_, '_>) -> bool {
    node.text()
        .and_then(|s| s.split_whitespace().nth(1))
        .and_then(|n| n.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code))
}

fn property<'a>(row: Node<'a, 'a>, ns: &str, name: &str) -> Option<Node<'a, 'a>> {
    row.children()
        .filter(|s| tag(*s, D, "propstat"))
        .filter(|s| child(*s, D, "status").is_some_and(success))
        .filter_map(|s| child(s, D, "prop"))
        .find_map(|p| child(p, ns, name))
}

fn xml(bytes: &[u8]) -> Result<Document<'_>> {
    let doc = Document::parse(std::str::from_utf8(bytes)?)?;
    ensure!(
        tag(doc.root_element(), D, "multistatus"),
        "Expected a complete CalDAV multistatus"
    );
    Ok(doc)
}

fn rows<'a>(doc: &'a Document<'a>) -> impl Iterator<Item = Node<'a, 'a>> {
    doc.root_element()
        .children()
        .filter(|n| tag(*n, D, "response"))
}

fn dav(api: &Api, verb: &[u8], start: Url, depth: &str, body: String) -> Result<(Url, Reply)> {
    let mut url = start;
    for _ in 0..5 {
        let req = api
            .request(Method::from_bytes(verb)?, url.clone())?
            .header("Depth", depth)
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body.clone());
        let reply = send(req)?;
        if matches!(reply.status.as_u16(), 301 | 302 | 307 | 308) {
            url = url.join(
                reply
                    .location
                    .as_deref()
                    .context("Incomplete CalDAV redirect")?,
            )?;
            api.trusted(&url)?;
        } else {
            reply.ok()?;
            return Ok((url, reply));
        }
    }
    bail!("Too many CalDAV discovery redirects")
}

fn propfind(api: &Api, url: Url, depth: &str, props: &str) -> Result<(Url, Reply)> {
    dav(
        api,
        b"PROPFIND",
        url,
        depth,
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop>{props}</D:prop></D:propfind>"#
        ),
    )
}

fn href(row: Node<'_, '_>, base: &Url) -> Result<Url> {
    Ok(base.join(
        child(row, D, "href")
            .and_then(|v| v.text())
            .context("CalDAV response lacks its resource address")?,
    )?)
}

pub(super) fn principal(api: &Api) -> Result<Url> {
    let (base, reply) = propfind(api, api.root.clone(), "0", "<D:current-user-principal/>")?;
    let doc = xml(&reply.body)?;
    let principal = rows(&doc)
        .find_map(|r| property(r, D, "current-user-principal"))
        .and_then(|p| child(p, D, "href"))
        .and_then(|v| v.text())
        .context("CalDAV did not return its current principal")?;
    let url = base.join(principal)?;
    api.trusted(&url)?;
    Ok(url)
}

pub fn calendars(api: &Api) -> Result<Vec<Calendar>> {
    let (base, reply) = propfind(api, principal(api)?, "0", "<C:calendar-home-set/>")?;
    let doc = xml(&reply.body)?;
    let mut result = Vec::new();
    let mut homes = rows(&doc)
        .filter_map(|r| property(r, C, "calendar-home-set"))
        .flat_map(|p| p.children().filter(|n| tag(*n, D, "href")))
        .filter_map(|p| p.text())
        .peekable();
    ensure!(
        homes.peek().is_some(),
        "CalDAV did not return a calendar home"
    );
    for target in homes {
        let (base, reply) = propfind(
            api,
            base.join(target)?,
            "1",
            "<D:resourcetype/><D:displayname/><D:current-user-privilege-set/><C:supported-calendar-component-set/>",
        )?;
        let doc = xml(&reply.body)?;
        for row in rows(&doc) {
            let Some(kind) = property(row, D, "resourcetype") else {
                continue;
            };
            if child(kind, C, "calendar").is_none() {
                continue;
            }
            if property(row, C, "supported-calendar-component-set").is_some_and(|v| {
                !v.children()
                    .any(|n| tag(n, C, "comp") && n.attribute("name") == Some("VEVENT"))
            }) {
                continue;
            }
            let url = href(row, &base)?;
            api.trusted(&url)?;
            let allowed = |name| {
                property(row, D, "current-user-privilege-set")
                    .is_some_and(|p| p.descendants().any(|n| tag(n, D, name)))
            };
            result.push(Calendar {
                id: url.to_string(),
                name: property(row, D, "displayname")
                    .and_then(|v| v.text())
                    .unwrap_or("Calendar")
                    .into(),
                writable: allowed("all")
                    || allowed("write")
                    || (allowed("bind") && allowed("unbind") && allowed("write-content")),
                // DAV privileges describe this principal; they do not establish every sharing recipient.
                audience: Audience::Unknown,
            });
        }
    }
    Ok(result)
}

fn collection(api: &Api, id: &str) -> Result<Url> {
    let mut url = Url::parse(id)?;
    api.trusted(&url)?;
    ensure!(url.query().is_none(), "Invalid CalDAV collection");
    if !url.path().ends_with('/') {
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid CalDAV path"))?
            .push("");
    }
    Ok(url)
}

fn item(api: &Api, calendar: &Url, id: &str) -> Result<Url> {
    let url = calendar.join(id)?;
    api.trusted(&url)?;
    let leaf = url.path().strip_prefix(calendar.path()).unwrap_or("");
    let safe = leaf.to_ascii_lowercase();
    ensure!(
        url.origin() == calendar.origin()
            && url.query().is_none()
            && !leaf.is_empty()
            && !leaf.contains('/')
            && !safe.contains("%2f")
            && !safe.contains("%5c"),
        "CalDAV item lies outside its selected collection"
    );
    Ok(url)
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

fn timezone(name: &str) -> Result<chrono_tz::Tz> {
    name.trim_matches('"')
        .parse()
        .context("Unrecognized CalDAV time zone")
}

fn metadata(api: &Api, cal: &Url) -> Result<(Option<chrono_tz::Tz>, bool)> {
    let (_, r) = propfind(
        api,
        cal.clone(),
        "0",
        "<C:calendar-timezone/><C:calendar-timezone-id/><D:current-user-privilege-set/>",
    )?;
    let doc = xml(&r.body)?;
    let zone = rows(&doc).find_map(|row| {
        property(row, C, "calendar-timezone-id")
            .and_then(|n| n.text())
            .or_else(|| {
                property(row, C, "calendar-timezone")
                    .and_then(|n| n.text())
                    .and_then(|v| v.lines().find_map(|s| s.trim().strip_prefix("TZID:")))
            })
    });
    let writable = rows(&doc)
        .filter_map(|r| property(r, D, "current-user-privilege-set"))
        .any(|p| {
            p.descendants().any(|n| {
                ["all", "write", "write-content"]
                    .iter()
                    .any(|k| tag(n, D, k))
            })
        });
    Ok((zone.and_then(|s| timezone(s).ok()), writable))
}

pub fn events(api: &Api, calendar: &str, w: &Window) -> Result<Vec<Event>> {
    let cal = collection(api, calendar)?;
    let (start, end) = (stamp(w.start), stamp(w.end));
    let query = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/><C:calendar-data><C:expand start="{start}" end="{end}"/></C:calendar-data></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:time-range start="{start}" end="{end}"/></C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#
    );
    let (base, reply) = dav(api, b"REPORT", cal.clone(), "1", query)?;
    let doc = xml(&reply.body)?;
    let (default_zone, editable) = if rows(&doc).next().is_some() {
        metadata(api, &cal)?
    } else {
        (None, false)
    };
    let mut result = Vec::new();
    let Auth::Basic(user, _) = &api.auth else {
        bail!("Missing iCloud credentials")
    };
    for row in rows(&doc) {
        if let Some(status) = child(row, D, "status") {
            ensure!(success(status), "Incomplete CalDAV source coverage");
        }
        let id = item(api, &cal, href(row, &base)?.as_str())?.to_string();
        let data = property(row, C, "calendar-data")
            .and_then(|v| v.text())
            .context("CalDAV omitted an event resource")?;
        let etag = property(row, D, "getetag")
            .and_then(|v| v.text())
            .context("CalDAV omitted an event version")?;
        result.extend(parse_events(data, &id, etag, user, default_zone, false)?);
    }
    // Expansion removes RRULE from the initial occurrence. Consult the original
    // resource in batches before offering a direct edit on an apparent singleton.
    if result.iter().any(|e| e.can_rename) {
        let verified = if editable {
            rename_candidates(api, &cal, &result, user).unwrap_or_default()
        } else {
            std::collections::HashSet::new()
        };
        for e in &mut result {
            e.can_rename &= verified.contains(&(e.remote_id.clone(), e.etag.clone()));
        }
    }
    Ok(result)
}

fn property_named<'a>(p: &'a [Property], key: &str) -> Option<&'a Property> {
    p.iter().find(|p| p.name.eq_ignore_ascii_case(key))
}

fn value<'a>(p: &'a [Property], key: &str) -> Option<&'a str> {
    property_named(p, key)?.value.as_deref()
}

fn param<'a>(p: &'a Property, name: &str) -> Option<&'a str> {
    p.params
        .as_ref()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))?
        .1
        .first()
        .map(String::as_str)
}

#[derive(Clone, Copy)]
enum Start {
    Day(NaiveDate),
    Time(DateTime<Utc>),
}

fn date(prop: &Property, default_zone: Option<chrono_tz::Tz>) -> Result<Start> {
    let text = prop
        .value
        .as_deref()
        .context("An iCalendar date is missing")?;
    if text.len() == 8 || param(prop, "VALUE").is_some_and(|s| s.eq_ignore_ascii_case("DATE")) {
        return Ok(Start::Day(NaiveDate::parse_from_str(text, "%Y%m%d")?));
    }
    let naive = NaiveDateTime::parse_from_str(text.trim_end_matches('Z'), "%Y%m%dT%H%M%S")?;
    if text.ends_with('Z') {
        return Ok(Start::Time(naive.and_utc()));
    }
    let tz = param(prop, "TZID")
        .map(timezone)
        .transpose()?
        .or(default_zone)
        .context("A floating event requires its calendar’s time zone")?;
    Ok(Start::Time(
        tz.from_local_datetime(&naive)
            .single()
            .context("Ambiguous iCalendar time")?
            .with_timezone(&Utc),
    ))
}

fn duration(text: &str) -> Result<Duration> {
    let mut rest = text
        .strip_prefix('+')
        .unwrap_or(text)
        .strip_prefix('P')
        .context("Invalid event duration")?;
    let mut out = Duration::zero();
    let mut clock = false;
    let mut counted = false;
    while !rest.is_empty() {
        if let Some(t) = rest.strip_prefix('T') {
            ensure!(!clock, "Invalid event duration");
            clock = true;
            rest = t;
            continue;
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        ensure!(digits > 0 && digits < rest.len(), "Invalid event duration");
        let n: i64 = rest[..digits].parse()?;
        let seconds = match (clock, rest.as_bytes()[digits]) {
            (false, b'W') => 604800,
            (false, b'D') => 86400,
            (true, b'H') => 3600,
            (true, b'M') => 60,
            (true, b'S') => 1,
            _ => bail!("Unsupported event duration"),
        };
        let term = Duration::try_seconds(
            n.checked_mul(seconds)
                .context("Event duration out of range")?,
        )
        .context("Event duration out of range")?;
        out = out
            .checked_add(&term)
            .context("Event duration out of range")?;
        rest = &rest[digits + 1..];
        counted = true;
    }
    ensure!(counted, "Empty event duration");
    Ok(out)
}

fn interval(p: &[Property], tz: Option<chrono_tz::Tz>) -> Result<Option<Span>> {
    let s = date(
        property_named(p, "DTSTART").context("Event has no start")?,
        tz,
    )?;
    let end = property_named(p, "DTEND")
        .map(|v| date(v, tz))
        .transpose()?;
    let len = value(p, "DURATION").map(duration).transpose()?;
    let span = match (s, end) {
        (Start::Day(start), Some(Start::Day(end))) => Span::AllDay { start, end },
        (Start::Time(start), Some(Start::Time(end))) => Span::Timed { start, end },
        (Start::Day(start), None) => {
            let duration = len.unwrap_or(Duration::days(1));
            ensure!(
                duration.num_seconds() % 86400 == 0,
                "An all-day duration must use whole days"
            );
            Span::AllDay {
                start,
                end: start
                    .checked_add_signed(duration)
                    .context("Invalid all-day end")?,
            }
        }
        (Start::Time(start), None) => {
            let Some(len) = len.filter(|d| !d.is_zero()) else {
                return Ok(None);
            };
            Span::Timed {
                start,
                end: start.checked_add_signed(len).context("Invalid event end")?,
            }
        }
        _ => bail!("Inconsistent date types in calendar event"),
    };
    span.validate()?;
    Ok(Some(span))
}

fn text_value(raw: &str) -> String {
    let mut chars = raw.chars();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => result.push('\n'),
                Some(escaped) => result.push(escaped),
                None => result.push(c),
            }
        } else {
            result.push(c);
        }
    }
    result
}

fn parse_events(
    data: &str,
    remote_id: &str,
    etag: &str,
    user: &str,
    tz: Option<chrono_tz::Tz>,
    owned: bool,
) -> Result<Vec<Event>> {
    let mut result = Vec::new();
    let mut objects = IcalParser::new(Cursor::new(data));
    let cal = objects.next().context("Empty calendar resource")??;
    ensure!(objects.next().is_none(), "Unexpected extra calendar object");
    if owned {
        ensure!(
            cal.events.len() == 1
                && cal.todos.is_empty()
                && cal.journals.is_empty()
                && cal.free_busys.is_empty(),
            "Owned resource contains additional calendar entries"
        );
    }
    for component in cal.events {
        let p = &component.properties;
        if value(p, "STATUS").is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED")) {
            continue;
        }
        ensure!(
            ["RRULE", "RDATE", "EXDATE", "EXRULE"]
                .iter()
                .all(|n| property_named(p, n).is_none()),
            "CalDAV server did not expand recurrence; prior blocks are preserved"
        );
        if owned {
            ensure!(
                ["ATTENDEE", "ORGANIZER", "RECURRENCE-ID"]
                    .iter()
                    .all(|n| property_named(p, n).is_none())
                    && component.alarms.is_empty(),
                "Owned item now has attendees, an alarm or a recurrence"
            );
        }
        let uid = value(p, "UID").context("Event has no UID")?;
        let id = if let Some(rid) = property_named(p, "RECURRENCE-ID") {
            let origin = match date(rid, tz)? {
                Start::Time(t) => t.to_rfc3339(),
                Start::Day(d) => d.to_string(),
            };
            serde_json::to_string(&[uid, &origin])?
        } else {
            uid.to_owned()
        };
        let Some(span) = interval(p, tz)? else {
            continue;
        };
        let declined = p
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case("ATTENDEE"))
            .any(|p| {
                p.value.as_deref().is_some_and(|s| {
                    s.to_lowercase()
                        .strip_prefix("mailto:")
                        .is_some_and(|m| m.eq_ignore_ascii_case(user))
                }) && param(p, "PARTSTAT").is_some_and(|s| s.eq_ignore_ascii_case("DECLINED"))
            });
        let response = p
            .iter()
            .filter(|prop| prop.name.eq_ignore_ascii_case("ATTENDEE"))
            .find(|prop| {
                prop.value.as_deref().is_some_and(|addr| {
                    addr.to_ascii_lowercase()
                        .strip_prefix("mailto:")
                        .is_some_and(|email| email.eq_ignore_ascii_case(user))
                })
            })
            .and_then(|prop| param(prop, "PARTSTAT"));
        let organizer = value(p, "ORGANIZER");
        let invitation = organizer.is_some()
            && response.is_some_and(|v| {
                v.eq_ignore_ascii_case("ACCEPTED") || v.eq_ignore_ascii_case("TENTATIVE")
            });
        let agenda = property_named(p, "X-SYNTHESIS-AGENDA").is_some()
            || uid.to_ascii_lowercase().ends_with("@agenda.invalid");
        let mirror_key = if agenda {
            Some("agenda-output".to_owned())
        } else {
            value(p, MARK).map(str::to_owned)
        };
        let altered = mirror_key.as_ref().is_some_and(|key| {
            key.starts_with("scs2-")
                && ([
                    "ATTENDEE",
                    "ORGANIZER",
                    "RECURRENCE-ID",
                    "DESCRIPTION",
                    "LOCATION",
                    "URL",
                    "ATTACH",
                    "CATEGORIES",
                    "CONFERENCE",
                ]
                .iter()
                .any(|n| property_named(p, n).is_some())
                    || !component.alarms.is_empty()
                    || uid != format!("{key}@calendar-sync.synthesiswork.org")
                    || value(p, "TRANSP").is_some_and(|s| s.eq_ignore_ascii_case("TRANSPARENT"))
                    || (value(p, "SUMMARY") == Some("Busy")
                        && value(p, "CLASS") != Some("PRIVATE")))
        });
        result.push(Event {
            evidence: crate::Evidence {
                organizer: organizer.map(str::to_owned),
                invitation,
                response: response.map(str::to_owned),
                altered,
                ..Default::default()
            },
            id,
            remote_id: remote_id.into(),
            ical_uid: Some(uid.to_owned()),
            mobile_link: crate::mobile_digest(
                &text_value(value(p, "DESCRIPTION").unwrap_or("")),
                value(p, MARK),
            ),
            open_url: None,
            can_rename: !owned && !agenda && original_shape(p, user),
            span,
            declined,
            free: value(p, "TRANSP").is_some_and(|s| s.eq_ignore_ascii_case("TRANSPARENT")),
            title: text_value(value(p, "SUMMARY").unwrap_or("")),
            notes: text_value(value(p, "DESCRIPTION").unwrap_or("")),
            mirror_key,
            etag: Some(etag.into()),
        });
    }
    Ok(result)
}

fn folded(line: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    for c in line.chars() {
        if count + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            count = 1;
        }
        out.push(c);
        count += c.len_utf8();
    }
    out
}

fn serialize(m: &Mirror) -> String {
    let (start, end) = match &m.span {
        Span::Timed { start, end } => (
            format!("DTSTART:{}", stamp(*start)),
            format!("DTEND:{}", stamp(*end)),
        ),
        Span::AllDay { start, end } => (
            format!("DTSTART;VALUE=DATE:{}", start.format("%Y%m%d")),
            format!("DTEND;VALUE=DATE:{}", end.format("%Y%m%d")),
        ),
    };
    let mut lines = [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//Synthesis Work//Calendar Sync//EN",
        "BEGIN:VEVENT",
        &format!("UID:{}@calendar-sync.synthesiswork.org", m.key),
        &format!("DTSTAMP:{}", stamp(Utc::now())),
        &start,
        &end,
        &format!("SUMMARY:{}", m.title),
        "TRANSP:OPAQUE",
        &format!("{MARK}:{}", m.key),
    ]
    .map(folded)
    .to_vec();
    if m.key.starts_with("scs2-") && m.title == "Busy" {
        lines.push("CLASS:PRIVATE".into());
    }
    lines.extend(["END:VEVENT".into(), "END:VCALENDAR".into()]);
    lines.join("\r\n") + "\r\n"
}

pub(super) fn absent(api: &Api, cal: &str, id: &str) -> Result<bool> {
    let url = item(api, &collection(api, cal)?, id)?;
    let reply = send(api.request(Method::GET, url)?)?;
    if matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Ok(true);
    }
    reply.ok()?;
    Ok(false)
}

fn read_owned(api: &Api, url: &Url, key: &str) -> Result<Option<(Receipt, Event, String)>> {
    let reply = send(api.request(Method::GET, url.clone())?)?;
    if matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Ok(None);
    }
    reply.ok()?;
    let receipt = Receipt {
        id: url.to_string(),
        etag: reply
            .etag
            .context("CalDAV supplied no version for the mirror")?,
    };
    check_receipt(&receipt)?;
    let raw = String::from_utf8(reply.body)?;
    let mut events = parse_events(&raw, url.as_str(), &receipt.etag, "", None, true)?;
    let event = events.pop().context("Missing owned VEVENT")?;
    ensure!(
        event.mirror_key.as_deref() == Some(key) && !event.evidence.altered,
        "CalDAV resource does not belong to this route"
    );
    Ok(Some((receipt, event, raw)))
}

pub(super) fn lookup_owned(
    api: &Api,
    cal: &str,
    key: &str,
    previous: Option<&Receipt>,
) -> Result<Option<Event>> {
    let calendar = collection(api, cal)?;
    let url = match previous {
        Some(receipt) => item(api, &calendar, &receipt.id)?,
        None => item(api, &calendar, &format!("{key}.ics"))?,
    };
    Ok(read_owned(api, &url, key)?.map(|(_, event, _)| event))
}

pub fn put(api: &Api, cal: &str, m: &Mirror, previous: Option<&Receipt>) -> Result<Receipt> {
    let cal = collection(api, cal)?;
    let canonical = item(api, &cal, &format!("{}.ics", m.key))?;
    let mut url = if let Some(p) = previous {
        item(api, &cal, &p.id)?
    } else {
        canonical.clone()
    };
    let mut observed = read_owned(api, &url, &m.key)?;
    if m.key.starts_with("scs2-") {
        ensure!(
            observed.as_ref().map(|(r, _, _)| r) == previous,
            "CalDAV ownership or version changed. Review before writing"
        );
    }
    if observed.is_none() && url != canonical {
        url = canonical;
        observed = read_owned(api, &url, &m.key)?;
    }
    let mut req = api
        .request(Method::PUT, url.clone())?
        .header("Content-Type", "text/calendar; charset=utf-8");
    if let Some((receipt, event, _)) = observed {
        if let Some(expected) = previous.filter(|p| p.id == receipt.id) {
            ensure!(
                expected == &receipt,
                "The destination mirror changed independently; refresh before writing"
            );
        }
        if event.title == m.title
            && event.span == m.span
            && event.mobile_link == m.mobile_link
            && !event.free
        {
            return Ok(receipt);
        }
        req = req.header("If-Match", receipt.etag);
    } else {
        req = req.header("If-None-Match", "*");
    }
    let reply = api.send_mutation(req.body(serialize(m)))?;
    // A concurrent creator's conditional write may have won; prove that the
    // winning resource already contains precisely the requested mirror.
    if reply.status == StatusCode::PRECONDITION_FAILED
        && previous.is_none()
        && let Some((rec, event, _)) = read_owned(api, &url, &m.key)?
        && event.title == m.title
        && event.span == m.span
        && event.mobile_link == m.mobile_link
        && !event.free
    {
        return Ok(rec);
    }
    reply.ok()?;
    if let Some(etag) = reply.etag {
        let r = Receipt {
            id: url.to_string(),
            etag,
        };
        check_receipt(&r)?;
        return Ok(r);
    }
    let (r, event, _) =
        read_owned(api, &url, &m.key)?.context("CalDAV write could not be verified")?;
    ensure!(
        event.title == m.title
            && event.span == m.span
            && event.mobile_link == m.mobile_link
            && !event.free,
        "CalDAV readback differs from the requested mirror"
    );
    Ok(r)
}

fn replace_summary(raw: &str, title: &str) -> String {
    let mut out = String::new();
    let mut in_event = false;
    let mut nested = 0usize;
    let mut suppress_continuation = false;
    for line in raw.lines() {
        if line.starts_with([' ', '\t']) {
            if !suppress_continuation {
                out.push_str(line);
                out.push_str("\r\n");
            }
            continue;
        }
        suppress_continuation = false;
        let upper = line.to_ascii_uppercase();
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
        } else if line.eq_ignore_ascii_case("END:VEVENT") {
            in_event = false;
            out.push_str(&folded(&format!("SUMMARY:{title}")));
            out.push_str("\r\n");
        } else if in_event && upper.starts_with("BEGIN:") {
            nested += 1;
        } else if in_event && upper.starts_with("END:") {
            nested = nested.saturating_sub(1);
        }
        if in_event
            && nested == 0
            && line
                .split([';', ':'])
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case("SUMMARY"))
        {
            suppress_continuation = true;
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

pub fn redact(api: &Api, cal: &str, key: &str, prev: &Receipt) -> Result<Option<Receipt>> {
    let url = item(api, &collection(api, cal)?, &prev.id)?;
    let Some((current, event, raw)) = read_owned(api, &url, key)? else {
        return Ok(None);
    };
    if key.starts_with("scs2-") {
        ensure!(
            &current == prev,
            "The destination version changed. Review before redacting"
        );
        let mirror = Mirror {
            key: key.into(),
            title: "Busy".into(),
            span: event.span,
            mobile_link: None,
        };
        return put(api, cal, &mirror, Some(prev)).map(Some);
    }
    if event.title == "Busy" {
        return Ok(Some(current));
    }
    let reply = api.send_mutation(
        api.request(Method::PUT, url.clone())?
            .header("If-Match", current.etag)
            .header("Content-Type", "text/calendar; charset=utf-8")
            .body(replace_summary(&raw, "Busy")),
    )?;
    if matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Ok(None);
    }
    reply.ok()?;
    if let Some(etag) = reply.etag {
        let r = Receipt {
            id: url.into(),
            etag,
        };
        check_receipt(&r)?;
        return Ok(Some(r));
    }
    let Some((r, updated, _)) = read_owned(api, &url, key)? else {
        return Ok(None);
    };
    ensure!(
        updated.title == "Busy",
        "CalDAV did not confirm the generic mirror title"
    );
    Ok(Some(r))
}

pub fn remove(api: &Api, cal: &str, key: &str, prev: &Receipt) -> Result<()> {
    let url = item(api, &collection(api, cal)?, &prev.id)?;
    let Some((current, _, _)) = read_owned(api, &url, key)? else {
        return Ok(());
    };
    ensure!(
        current == *prev,
        "The destination mirror changed independently; refresh before deleting"
    );
    let reply = api.send_mutation(
        api.request(Method::DELETE, url)?
            .header("If-Match", &prev.etag),
    )?;
    if !matches!(reply.status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        reply.ok()?;
    }
    Ok(())
}

fn original_shape(p: &[Property], user: &str) -> bool {
    ![
        "ATTENDEE",
        "RECURRENCE-ID",
        "RRULE",
        "RDATE",
        "EXDATE",
        "EXRULE",
        MARK,
        "X-SYNTHESIS-AGENDA",
    ]
    .iter()
    .any(|n| property_named(p, n).is_some())
        && !value(p, "STATUS").is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
        && !value(p, "DESCRIPTION").is_some_and(|s| s.contains(crate::MOBILE_PREFIX))
        && !value(p, "UID").is_some_and(|s| {
            s.ends_with("@calendar-sync.synthesiswork.org")
                || s.to_ascii_lowercase().ends_with("@agenda.invalid")
        })
        && value(p, "ORGANIZER").is_none_or(|o| o.eq_ignore_ascii_case(&format!("mailto:{user}")))
}

fn editable_raw(data: &str, user: &str) -> Result<bool> {
    let mut objects = IcalParser::new(Cursor::new(data));
    let cal = objects.next().context("Empty calendar resource")??;
    Ok(objects.next().is_none()
        && cal.events.len() == 1
        && cal.todos.is_empty()
        && cal.journals.is_empty()
        && cal.free_busys.is_empty()
        && value(&cal.properties, "METHOD").is_none_or(|s| s.eq_ignore_ascii_case("PUBLISH"))
        && original_shape(&cal.events[0].properties, user))
}

fn rename_candidates(
    api: &Api,
    cal: &Url,
    events: &[Event],
    user: &str,
) -> Result<std::collections::HashSet<(String, Option<String>)>> {
    let ids: std::collections::BTreeSet<_> = events
        .iter()
        .filter(|e| e.can_rename)
        .map(|e| e.remote_id.as_str())
        .collect();
    let mut confirmed = std::collections::HashSet::new();
    for batch in ids.into_iter().collect::<Vec<_>>().chunks(80) {
        let mut query = format!(
            r#"<C:calendar-multiget xmlns:D="DAV:" xmlns:C="{C}"><D:prop><D:getetag/><C:calendar-data/></D:prop>"#
        );
        for id in batch {
            let url = item(api, cal, id)?;
            query.push_str(&format!(
                "<D:href>{}</D:href>",
                url.path().replace('&', "&amp;").replace('<', "&lt;")
            ));
        }
        query.push_str("</C:calendar-multiget>");
        let (base, reply) = dav(api, b"REPORT", cal.clone(), "1", query)?;
        let doc = xml(&reply.body)?;
        for row in rows(&doc) {
            let id = item(api, cal, href(row, &base)?.as_str())?.to_string();
            if let (Some(data), Some(tag)) = (
                property(row, C, "calendar-data").and_then(|p| p.text()),
                property(row, D, "getetag").and_then(|p| p.text()),
            ) && editable_raw(data, user)?
            {
                confirmed.insert((id, Some(tag.to_owned())));
            }
        }
    }
    Ok(confirmed)
}

pub fn edit_original(api: &Api, cal: &str, previous: &Receipt, title: &str) -> Result<Receipt> {
    let cal = collection(api, cal)?;
    let url = item(api, &cal, &previous.id)?;
    ensure!(
        url.as_str() == previous.id && metadata(api, &cal)?.1,
        "This calendar does not grant event editing"
    );
    let Auth::Basic(user, _) = &api.auth else {
        bail!("Missing iCloud credentials")
    };
    let source = send(api.request(Method::GET, url.clone())?)?;
    source.ok()?;
    ensure!(
        source.etag.as_deref() == Some(previous.etag.as_str()),
        "The original changed; refresh it before saving"
    );
    let raw = std::str::from_utf8(&source.body)?;
    ensure!(
        editable_raw(raw, user)?,
        "Open the original in its calendar to edit this event"
    );
    let text = title
        .replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,");
    let description = replace_summary(raw, &text);
    let reply = api.send_mutation(
        api.request(Method::PUT, url.clone())?
            .header("If-Match", &previous.etag)
            .header("Content-Type", "text/calendar; charset=utf-8")
            .body(description),
    )?;
    reply.ok()?;
    let etag = match reply.etag {
        Some(v) => v,
        None => {
            let fetched = send(api.request(Method::GET, url)?)?;
            fetched.ok()?;
            let raw = std::str::from_utf8(&fetched.body)?;
            ensure!(
                editable_raw(raw, user)?,
                "The original changed during readback"
            );
            let cal = IcalParser::new(Cursor::new(raw))
                .next()
                .context("Empty calendar response")??;
            ensure!(
                value(&cal.events[0].properties, "SUMMARY")
                    .map(text_value)
                    .as_deref()
                    == Some(title),
                "The calendar did not confirm the original title"
            );
            fetched
                .etag
                .context("CalDAV supplied no updated event version")?
        }
    };
    let r = Receipt {
        id: previous.id.clone(),
        etag,
    };
    check_receipt(&r)?;
    Ok(r)
}
