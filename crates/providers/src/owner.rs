//! Interactive, version-bound owner actions. Never grants access or touches routes.
use crate::{Account, Event, Provider, ProviderKind, Span, Window, auth, cloud, http};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, Days, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerDraft {
    pub account: String,
    pub zone: String,
    pub selection: String,
    pub mode: String,
    pub event: Option<String>,
    proof: Option<String>,
    pub nonce: Option<String>,
    notify: bool,
    response: Option<String>,
    guests: Option<Vec<String>>,
    changes: Option<Changes>,
}
#[derive(Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct Changes {
    title: Option<String>,
    place: Option<String>,
    notes: Option<String>,
    busy: Option<bool>,
    visibility: Option<String>,
    when: Option<When>,
    reminder: Option<i64>,
    guests: Option<Vec<String>>,
    confirm: Option<bool>,
    repeat: Option<Repeat>,
    event_zone: Option<String>,
    conference: Option<bool>,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Repeat {
    frequency: String,
    count: u16,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct When {
    day: bool,
    start: String,
    end: String,
}
impl When {
    fn span(&self, zone: Tz) -> Result<Span> {
        let parse = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M");
        let (a, b) = (parse(&self.start)?, parse(&self.end)?);
        let span = if self.day {
            ensure!(
                a.time() == chrono::NaiveTime::MIN && b.time() == chrono::NaiveTime::MIN,
                "Use exclusive whole days"
            );
            Span::AllDay {
                start: a.date(),
                end: b.date(),
            }
        } else {
            let at = |t| {
                zone.from_local_datetime(&t)
                    .single()
                    .map(|v| v.with_timezone(&Utc))
                    .context("Ambiguous or skipped time")
            };
            Span::Timed {
                start: at(a)?,
                end: at(b)?,
            }
        };
        span.validate()?;
        Ok(span)
    }
}

pub struct OwnerCalendar<'a> {
    api: &'a http::Api,
    id: String,
    email: String,
    selection: String,
    conference: bool,
}
#[derive(Serialize, PartialEq, Eq)]
enum Action {
    Save,
    Cancel,
    Reply(String),
}
pub struct PreparedOwner<'a> {
    api: &'a http::Api,
    calendar: String,
    original: Option<Event>,
    projected: Event,
    before: Value,
    body: Value,
    notify: Vec<String>,
    action: Action,
    owner: String,
}
fn hash(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

impl Provider {
    /// Observe existing consent only. Delegated calendars and unverified aliases stay read only.
    pub fn owner_calendar(&self, account: &Account, id: &str) -> Result<OwnerCalendar<'_>> {
        ensure!(
            self.kind == account.provider && self.kind != ProviderKind::Icloud,
            "Open the original calendar."
        );
        let principal = auth::owner_principal(account)?;
        self.checked_owner(&principal, id)
    }
    fn checked_owner(&self, principal: &str, id: &str) -> Result<OwnerCalendar<'_>> {
        let api = &self.api;
        ensure!(
            self.account_identity()? == principal,
            "The connected account changed."
        );
        let (email, conference) = match self.kind {
            ProviderKind::Google => {
                let cal =
                    cloud::get(api, api.endpoint(&["users", "me", "calendarList", id])?)?.json()?;
                ensure!(
                    id == principal
                        && cal["id"] == id
                        && cal["primary"] == true
                        && cal["accessRole"] == "owner",
                    "Select an owned primary calendar."
                );
                (
                    principal.to_string(),
                    cal["conferenceProperties"]["allowedConferenceSolutionTypes"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|v| v == "hangoutsMeet")),
                )
            }
            ProviderKind::Outlook => {
                let mut url = api.endpoint(&["me"])?;
                url.query_pairs_mut()
                    .append_pair("$select", "id,mail,userPrincipalName");
                let me = cloud::get(api, url)?.json()?;
                let cal = cloud::get(api, api.endpoint(&["me", "calendars", id])?)?.json()?;
                let addr = http::field(&cal["owner"], "address")?;
                ensure!(
                    me["id"] == principal
                        && cal["id"] == id
                        && cal["canEdit"] == true
                        && ["mail", "userPrincipalName"].iter().any(|k| me[*k]
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case(addr))),
                    "Select your own writable calendar."
                );
                (
                    addr.into(),
                    cal["allowedOnlineMeetingProviders"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|v| v == "teamsForBusiness")),
                )
            }
            _ => bail!("Provider does not support owner edits."),
        };
        let selection = hash(&json!(["owner-v1", self.kind, principal, id, email]));
        Ok(OwnerCalendar {
            api,
            id: id.into(),
            email,
            selection,
            conference,
        })
    }
}

fn guest_list(row: &Value) -> Result<&[Value]> {
    match row.get("attendees") {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .context("Incomplete attendee list"),
    }
}
fn rich(row: &Value, google: bool) -> bool {
    if google {
        row["description"]
            .as_str()
            .is_some_and(|s| s.contains(['<', '>', '&']))
    } else {
        // A body preview can be truncated or omit a meeting's hidden markup.
        !row.is_null()
            && (row["body"]["contentType"]
                .as_str()
                .is_none_or(|s| !s.eq_ignore_ascii_case("text"))
                || !row["body"]["content"].is_string()
                || row["isOnlineMeeting"] == true
                || !row["onlineMeeting"].is_null())
    }
}
fn mail(g: &Value, google: bool) -> Result<&str> {
    if google {
        http::field(g, "email")
    } else {
        http::field(&g["emailAddress"], "address")
    }
}
fn recipients(row: &Value, google: bool) -> Result<Vec<String>> {
    guest_list(row)?
        .iter()
        .filter(|g| !google || g["self"] != true)
        .map(|g| mail(g, google).map(str::to_owned))
        .collect()
}
// A provider replaces the complete array. Reuse retained rows verbatim, including
// room flags, RSVP, optional status and metadata the editor does not understand.
fn replace_guests(
    before: &Value,
    google: bool,
    owner: &str,
    requested: &[String],
) -> Result<Vec<Value>> {
    ensure!(requested.len() <= 200, "Use at most 200 guests.");
    let mut kept = Vec::new();
    let mut existing = BTreeMap::new();
    for item in guest_list(before)? {
        let address = mail(item, google)?.to_lowercase();
        if google && item["self"] == true {
            ensure!(
                kept.is_empty() && address.eq_ignore_ascii_case(owner),
                "Cannot verify the organizer."
            );
            kept.push(item.clone());
        } else {
            ensure!(
                !address.eq_ignore_ascii_case(owner)
                    && item["organizer"] != true
                    && existing.insert(address, item).is_none(),
                "Incomplete guest data."
            );
        }
    }
    let mut unique = BTreeSet::from([owner.to_lowercase()]);
    for address in requested {
        let (name, domain) = address.split_once('@').context("Check guest addresses.")?;
        let key = address.to_lowercase();
        ensure!(
            !name.is_empty()
                && domain.contains('.')
                && !domain.contains('@')
                && domain.split('.').all(|s| !s.is_empty())
                && address.len() <= 254
                && !address
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || "<>,;".contains(c))
                && unique.insert(key.clone()),
            "Invalid or duplicate guest."
        );
        kept.push(if let Some(item) = existing.get(&key) {
            (*item).clone()
        } else if google {
            json!({"email":address})
        } else {
            json!({"emailAddress":{"address":address},"type":"required"})
        });
    }
    Ok(kept)
}
fn safe_link(v: &Value) -> Option<&str> {
    let raw = v.as_str()?;
    let url = url::Url::parse(raw).ok()?;
    (raw.starts_with("https://")
        && !raw.contains('\\')
        && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(raw)
}
fn video_link(row: &Value, google: bool) -> Option<&str> {
    if google {
        safe_link(&row["hangoutLink"]).or_else(|| {
            row["conferenceData"]["entryPoints"]
                .as_array()?
                .iter()
                .filter(|p| p["entryPointType"] == "video")
                .find_map(|p| safe_link(&p["uri"]))
        })
    } else {
        safe_link(&row["onlineMeeting"]["joinUrl"])
    }
}
fn normalized_response(s: &str) -> &str {
    match s {
        "tentativelyAccepted" => "tentative",
        "notResponded" | "none" => "needsAction",
        _ => s,
    }
}
fn proposals_allowed(row: &Value) -> bool {
    row["allowNewTimeProposals"] == true
        && row["type"] == "singleInstance"
        && row["isAllDay"] == false
        && row["seriesMasterId"].is_null()
        && row["isOrganizer"] == false
}
fn version(e: &Event) -> Result<&str> {
    let tag = e.etag.as_deref().context("Missing revision")?;
    let quoted = tag.strip_prefix("W/").unwrap_or(tag);
    ensure!(
        quoted.len() > 2
            && quoted.starts_with('"')
            && quoted.ends_with('"')
            && !quoted[1..quoted.len() - 1].contains(['"', ',', '\r', '\n']),
        "Invalid revision"
    );
    Ok(tag)
}

impl OwnerCalendar<'_> {
    pub fn selection(&self) -> &str {
        &self.selection
    }
    pub fn capabilities(&self) -> Value {
        json!({"kind":self.api.kind,"selection":self.selection,"identity":self.email,
               "conference":self.conference,"proposals":!self.google()})
    }
    fn google(&self) -> bool {
        self.api.kind == ProviderKind::Google
    }
    fn role(&self, row: &Value, e: &Event) -> Result<&'static str> {
        version(e)?;
        ensure!(
            e.mirror_key.is_none()
                && !e.evidence.altered
                && e.mobile_link.is_none()
                && !e.notes.contains(crate::MOBILE_PREFIX)
                && row["locked"] != true
                && row["attendeesOmitted"] != true
                && row["endTimeUnspecified"] != true
                && row["recurrence"].is_null()
                && row["status"] != "cancelled"
                && row["isCancelled"] != true,
            "This is not an editable original."
        );
        let host = e
            .evidence
            .organizer
            .as_deref()
            .context("Missing organizer")?;
        let mine = host.eq_ignore_ascii_case(&self.email);
        if self.google() {
            ensure!(
                row.get("eventType").is_none_or(|k| k == "default"),
                "Special Google event."
            );
            if row["organizer"]["self"] == true && mine {
                return Ok("edit");
            }
            let me: Vec<_> = guest_list(row)?
                .iter()
                .filter(|g| g["self"] == true)
                .collect();
            ensure!(
                !mine
                    && row["organizer"]["self"] != true
                    && me.len() == 1
                    && me[0]["organizer"] != true
                    && me[0]["resource"] != true
                    && mail(me[0], true)?.eq_ignore_ascii_case(&self.email),
                "No verified attendee."
            );
            return Ok("respond");
        }
        ensure!(
            ((row["type"] == "singleInstance" && row["seriesMasterId"].is_null())
                || ((row["type"] == "exception" || row["type"] == "occurrence")
                    && row["seriesMasterId"].is_string()))
                && row["attendees"].is_array()
                && row["isDraft"] != true,
            "Open Outlook to finish a draft or edit a series."
        );
        if row["isOrganizer"] == true && mine {
            return Ok("edit");
        }
        let me: Vec<_> = guest_list(row)?
            .iter()
            .filter(|g| mail(g, false).is_ok_and(|s| s.eq_ignore_ascii_case(&self.email)))
            .collect();
        ensure!(
            row["isOrganizer"] == false
                && !mine
                && me.len() == 1
                && me[0]["type"] != "resource"
                && row["responseRequested"] != false
                && row["responseStatus"]["response"].is_string(),
            "No verified invitation for this account."
        );
        Ok("respond")
    }
    pub fn events(&self, w: &Window, zone: Tz) -> Result<Vec<(Event, Value)>> {
        let (rows, _) = cloud::owner_rows(self.api, &self.id, w, false, None)?;
        self.decorate(&rows, zone)
    }
    pub fn refreshed_events(
        &self,
        w: &Window,
        zone: Tz,
        cursors: &Value,
        next: &mut Value,
    ) -> Result<Vec<(Event, Value)>> {
        // The opaque value is carried over a private pipe, scoped to this
        // principal, calendar and exact dates. It is never a write capability.
        let key = hash(&json!(["agenda-feed-v1", self.selection, w]));
        let prior = cursors[&key].as_str();
        let (rows, token) = cloud::owner_rows(self.api, &self.id, w, true, prior)?;
        let events = self.decorate(&rows, zone)?;
        if let Some(cursor) = token {
            next[&key] = json!(cursor);
        }
        Ok(events)
    }
    fn decorate(&self, rows: &[Value], zone: Tz) -> Result<Vec<(Event, Value)>> {
        rows.iter()
            .map(|row| {
                let e = cloud::event(row, self.api.kind)?;
                let details = self.details(row, &e, zone).unwrap_or_default();
                Ok((e, details))
            })
            .collect()
    }
    fn details(&self, row: &Value, e: &Event, z: Tz) -> Result<Value> {
        let google = self.google();
        let kind = self.role(row, e);
        let (start, end) = match &e.span {
            Span::Timed { start, end } => (
                start.with_timezone(&z).naive_local(),
                end.with_timezone(&z).naive_local(),
            ),
            Span::AllDay { start, end } => (
                start.and_time(chrono::NaiveTime::MIN),
                end.and_time(chrono::NaiveTime::MIN),
            ),
        };
        let guests=guest_list(row)?.iter().map(|g|->Result<Value>{
            let email=mail(g,google)?;
            let name=if google {&g["displayName"]}else{&g["emailAddress"]["name"]};
            let status=if google {&g["responseStatus"]}else{&g["status"]["response"]};
            Ok(json!({"email":email,"name":name.as_str().unwrap_or(email),"response":normalized_response(status.as_str().unwrap_or("unknown")),
                "owner":if google {g["self"]==true} else {email.eq_ignore_ascii_case(&self.email)},
                "organizer":g["organizer"]==true || e.evidence.organizer.as_deref().is_some_and(|host|email.eq_ignore_ascii_case(host)),
                "room":g["resource"]==true || g["type"]=="resource","optional":g["optional"]==true || g["type"]=="optional",
                "comment":g["comment"].as_str().unwrap_or_default(),"additional":g["additionalGuests"].as_u64().unwrap_or_default()}))
        }).collect::<Result<Vec<_>>>()?;
        let shared = !recipients(row, google)?.is_empty();
        let location = if google {
            &row["location"]
        } else {
            &row["location"]["displayName"]
        };
        let video = video_link(row, google);
        let mut files:Vec<_>=row["attachments"].as_array().into_iter().flatten().map(|a|json!({"name":a[if google {"title"}else{"name"}].as_str().unwrap_or("Attachment"),"kind":a[if google {"mimeType"}else{"contentType"}].as_str().unwrap_or("File"),"url":if google {safe_link(&a["fileUrl"])} else {e.open_url.as_deref()}})).collect();
        if !google
            && ((row["hasAttachments"] == true && files.is_empty())
                || row["attachments@odata.nextLink"].is_string())
        {
            files.push(json!({"name":"View attachments in Outlook","kind":"Original event","url":e.open_url}));
        }
        let privacy = if google {
            row["visibility"].as_str().unwrap_or("default")
        } else {
            match row["sensitivity"].as_str() {
                Some("normal") | None => "default",
                Some(s) => s,
            }
        };
        let conference = if google {
            &row["conferenceData"]["conferenceSolution"]["name"]
        } else {
            &row["onlineMeetingProvider"]
        };
        let control = match kind {
            Ok(role) => {
                json!({"event":e.remote_id,"proof":version(e)?,"kind":role,"shared":shared,"rich":rich(row,google),
                "can_propose":!google && role=="respond" && proposals_allowed(row),
                "start":start.format("%Y-%m-%d %H:%M").to_string(),"end":end.format("%Y-%m-%d %H:%M").to_string()})
            }
            Err(err) => json!({"kind":"readonly","reason":err.to_string()}),
        };
        Ok(
            json!({"location":location,"organizer":e.evidence.organizer,"video":video,"privacy":privacy,
            "busy":!e.free,"response":e.evidence.response.as_deref().map(normalized_response),
            "details":{"organizer":e.evidence.organizer.as_deref().unwrap_or_default(),"notes":cloud::note(row,google),"files":files,"guests":guests,
                "repeating":row["recurringEventId"].is_string() || row["seriesMasterId"].is_string(),
                "zone":row["start"]["timeZone"].as_str().unwrap_or_default(),
                "conference":conference.as_str().filter(|s| *s!="unknown").unwrap_or_default(),"control":control}}),
        )
    }

    pub fn prepare(&self, d: &OwnerDraft) -> Result<PreparedOwner<'_>> {
        ensure!(
            self.selection == d.selection,
            "Refresh this calendar to verify identity."
        );
        let google = self.google();
        let mut before = Value::Null;
        let mut original = None;
        let mut body = json!({});
        let mut notify = vec![];
        let mut action = Action::Save;
        let create = d.mode == "create";
        if create {
            ensure!(
                d.event.is_none() && d.proof.is_none() && d.response.is_none(),
                "Invalid create."
            );
            let nonce = d.nonce.as_deref().context("Create identity required")?;
            ensure!(
                nonce.len() == 32
                    && nonce
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "Invalid create identity."
            );
            if google {
                body["id"] = json!(format!("ec{nonce}"));
            } else {
                body["transactionId"] = json!(uuid::Uuid::parse_str(nonce)?.to_string());
            }
            let guests = d.guests.as_ref().context("Guests required")?;
            let invited = replace_guests(&before, google, &self.email, guests)?;
            if !invited.is_empty() {
                body["attendees"] = json!(invited);
            }
            notify.clone_from(guests);
        } else {
            ensure!(
                d.nonce.is_none() && d.guests.is_none(),
                "Only new events can invite guests here."
            );
            let id = d.event.as_deref().context("Missing original identity")?;
            before =
                cloud::owner_existing(self.api, &self.id, id)?.context("Event unavailable.")?;
            let e = cloud::event(&before, self.api.kind)?;
            ensure!(
                e.remote_id == id
                    && Some(version(&e)?) == d.proof.as_deref()
                    && self.role(&before, &e)?
                        == match d.mode.as_str() {
                            "respond" | "propose" => "respond",
                            "edit" | "cancel" => "edit",
                            _ => bail!("Unsupported action."),
                        },
                "Refresh and compare with the latest original."
            );
            if d.mode == "respond" || d.mode == "propose" {
                let reply = d.response.as_deref().context("Missing response.")?;
                ensure!(
                    matches!(reply, "accepted" | "tentative" | "declined"),
                    "Invalid response."
                );
                action = Action::Reply(reply.into());
                if d.mode == "propose" {
                    ensure!(
                        !google && proposals_allowed(&before) && reply == "tentative",
                        "Time proposals are unavailable."
                    );
                    let changes = d.changes.as_ref().context("Missing proposal.")?;
                    let proposed = changes.when.as_ref().context("Missing proposal times.")?;
                    ensure!(
                        !proposed.day
                            && *changes
                                == Changes {
                                    when: Some(When {
                                        day: false,
                                        start: proposed.start.clone(),
                                        end: proposed.end.clone()
                                    }),
                                    ..Default::default()
                                },
                        "Supply only the proposed time."
                    );
                    let span = proposed.span(d.zone.parse()?)?;
                    ensure!(span != e.span, "Choose a different time.");
                    let (start, end) = cloud::stamps(&span, false);
                    body = json!({"sendResponse":true,"proposedNewTime":{"start":start,"end":end}});
                } else {
                    ensure!(
                        d.changes.is_none()
                            && e.evidence.response.as_deref().map(normalized_response)
                                != Some(reply),
                        "Invalid response."
                    );
                    body = if google {
                        json!({"attendeesOmitted":true,"attendees":[{"email":self.email,"responseStatus":reply}]})
                    } else {
                        json!({"sendResponse":true})
                    };
                }
                notify.push(e.evidence.organizer.clone().context("Missing organizer")?);
            } else {
                notify = recipients(&before, google)?;
                if d.mode == "cancel" {
                    ensure!(
                        d.response.is_none()
                            && d.changes.as_ref()
                                == Some(&Changes {
                                    confirm: Some(true),
                                    ..Default::default()
                                }),
                        "Explicit cancellation required."
                    );
                    action = Action::Cancel;
                    if google {
                        body = json!({"status":"cancelled"});
                    }
                }
            }
            original = Some(e);
        }
        if action == Action::Save {
            ensure!(d.response.is_none(), "Unexpected response.");
            let changes = d.changes.as_ref().context("Supply changes")?;
            ensure!(changes.confirm.is_none(), "Unexpected confirmation.");
            if let Some(list) = &changes.guests {
                ensure!(!create, "Include guests once.");
                let updated = replace_guests(&before, google, &self.email, list)?;
                let mut addresses = notify
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect::<BTreeSet<_>>();
                for email in list {
                    if addresses.insert(email.to_lowercase()) {
                        notify.push(email.clone());
                    }
                }
                body["attendees"] = json!(updated);
            }
            if let Some(add) = changes.conference {
                ensure!(
                    add && self.conference
                        && before["conferenceData"].is_null()
                        && before["hangoutLink"].is_null()
                        && before["isOnlineMeeting"] != true
                        && before["onlineMeeting"].is_null(),
                    "Conference creation is unavailable."
                );
                if google {
                    let id = hash(&json!([self.selection, d.nonce, d.event, d.proof]));
                    body["conferenceData"] = json!({"createRequest":{"requestId":id,"conferenceSolutionKey":{"type":"hangoutsMeet"}}});
                } else {
                    body["isOnlineMeeting"] = json!(true);
                    body["onlineMeetingProvider"] = json!("teamsForBusiness");
                }
            }
            changes.apply(&mut body, &before, google, d.zone.parse()?, create)?;
        }
        ensure!(
            d.notify != notify.is_empty(),
            "Review notification recipients."
        );
        let mut after = before.as_object().cloned().unwrap_or_default();
        if action == Action::Save {
            after.extend(body.as_object().unwrap().clone());
            if !google && body.get("body").is_some() {
                after.insert("bodyPreview".into(), body["body"]["content"].clone());
            }
        }
        if create && !google {
            after.insert("id".into(), body["transactionId"].clone());
        }
        let projected = cloud::event(&Value::Object(after), self.api.kind)?;
        Ok(PreparedOwner {
            api: self.api,
            calendar: self.id.clone(),
            original,
            projected,
            before,
            body,
            notify,
            owner: self.email.clone(),
            action,
        })
    }
}

impl Repeat {
    fn rule(&self, t: &When, z: Tz, g: bool) -> Result<Value> {
        ensure!(
            (2..=99).contains(&self.count),
            "Select two to 99 occurrences."
        );
        let stride = match self.frequency.as_str() {
            "daily" => 1,
            "weekly" => 7,
            _ => bail!("Unsupported frequency."),
        };
        let a = NaiveDateTime::parse_from_str(&t.start, "%Y-%m-%d %H:%M")?;
        let b = NaiveDateTime::parse_from_str(&t.end, "%Y-%m-%d %H:%M")?;
        ensure!(
            b <= a
                .checked_add_days(Days::new(stride))
                .context("Invalid date.")?,
            "Occurrences overlap."
        );
        if !t.day {
            for i in 1..u64::from(self.count) {
                for endpoint in [a, b] {
                    let local = endpoint
                        .checked_add_days(Days::new(i * stride))
                        .context("Invalid date.")?;
                    ensure!(
                        z.from_local_datetime(&local).single().is_some(),
                        "An occurrence falls in a skipped or repeated hour."
                    );
                }
            }
        }
        if g {
            return Ok(json!([format!(
                "RRULE:FREQ={};COUNT={}",
                self.frequency.to_uppercase(),
                self.count
            )]));
        }
        let mut pattern = json!({"type":self.frequency,"interval":1});
        if stride == 7 {
            let day = [
                "monday",
                "tuesday",
                "wednesday",
                "thursday",
                "friday",
                "saturday",
                "sunday",
            ][a.weekday().num_days_from_monday() as usize];
            pattern["daysOfWeek"] = json!([day]);
            pattern["firstDayOfWeek"] = json!("monday");
        }
        Ok(
            json!({"pattern":pattern,"range":{"type":"numbered","numberOfOccurrences":self.count,"startDate":a.date(),"recurrenceTimeZone":if t.day{"UTC"}else{z.name()}}}),
        )
    }
}
impl Changes {
    fn apply(&self, b: &mut Value, row: &Value, g: bool, z: Tz, create: bool) -> Result<()> {
        ensure!(
            !create || (self.title.is_some() && self.when.is_some()),
            "Title and time are required."
        );
        if let Some(s) = &self.title {
            ensure!(
                !s.trim().is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control),
                "Invalid title."
            );
            b[if g { "summary" } else { "subject" }] = json!(s);
        }
        if let Some(s) = &self.place {
            ensure!(
                s.len() <= 4096
                    && !s.contains('\0')
                    && (g || row["locations"].as_array().is_none_or(|a| a.len() <= 1)),
                "Use the original calendar for multiple locations."
            );
            b["location"] = if g {
                json!(s)
            } else {
                json!({"displayName":s})
            };
        }
        if let Some(s) = &self.notes {
            ensure!(
                s.len() <= 32000 && !s.contains('\0') && !rich(row, g),
                "Open the original to preserve rich notes."
            );
            if g {
                b["description"] = json!(
                    s.replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                );
            } else {
                b["body"] = json!({"contentType":"text","content":s});
            }
        }
        if let Some(v) = self.busy {
            if g {
                b["transparency"] = json!(if v { "opaque" } else { "transparent" });
            } else {
                b["showAs"] = json!(if v { "busy" } else { "free" });
            }
        }
        if let Some(s) = &self.visibility {
            ensure!(
                matches!(s.as_str(), "default" | "private"),
                "Unsupported privacy."
            );
            if g {
                b["visibility"] = json!(s);
            } else {
                b["sensitivity"] = json!(if s == "default" { "normal" } else { "private" });
            }
        }
        if let Some(t) = &self.when {
            let event_zone = self
                .event_zone
                .as_deref()
                .map(str::parse)
                .transpose()?
                .unwrap_or(z);
            let span = t.span(event_zone)?;
            let (a, c) = cloud::stamps(&span, g);
            if g {
                ensure!(
                    row["recurringEventId"].is_null() || t.day == row["start"]["date"].is_string(),
                    "Keep the occurrence date type."
                );
            } else {
                ensure!(
                    row["seriesMasterId"].is_null() || row["isAllDay"] == t.day,
                    "Keep the occurrence date type."
                );
                b["isAllDay"] = json!(t.day);
            }
            b["start"] = a;
            b["end"] = c;
            if !t.day && (self.event_zone.is_some() || self.repeat.is_some()) {
                for (key, stamp) in [("start", &t.start), ("end", &t.end)] {
                    b[key]["timeZone"] = json!(event_zone.name());
                    if !g {
                        b[key]["dateTime"] = json!(format!("{}:00", stamp.replace(' ', "T")));
                    }
                }
            }
            if let Some(repeat) = &self.repeat {
                ensure!(
                    row["seriesMasterId"].is_null()
                        && row["recurringEventId"].is_null()
                        && row["recurrence"].is_null(),
                    "Open the original to change an existing series."
                );
                b["recurrence"] = repeat.rule(t, event_zone, g)?;
            }
        } else {
            ensure!(
                self.event_zone.is_none() && self.repeat.is_none(),
                "Include the time and zone for all occurrences."
            );
        }
        if let Some(m) = self.reminder {
            ensure!(
                matches!(m, -1 | 0 | 5 | 10 | 15 | 30 | 60),
                "Check reminder."
            );
            if g {
                b["reminders"] = if m < 0 {
                    json!({"useDefault":true})
                } else if m == 0 {
                    json!({"useDefault":false})
                } else {
                    json!({"useDefault":false,"overrides":[{"method":"popup","minutes":m}]})
                };
            } else {
                ensure!(m >= 0, "Select an explicit Outlook reminder.");
                b["isReminderOn"] = json!(m > 0);
                if m > 0 {
                    b["reminderMinutesBeforeStart"] = json!(m);
                }
            }
        }
        ensure!(create || b != &json!({}), "No changes.");
        Ok(())
    }
}

fn contains_fields(got: &Value, want: &Value) -> bool {
    match want.as_object() {
        Some(fields) => fields.iter().all(|(key, v)| contains_fields(&got[key], v)),
        None => got == want,
    }
}
fn same_guests(expected: &Value, read: &Value, g: bool) -> Result<bool> {
    let select = |v: &Value| -> Result<BTreeMap<String, Value>> {
        let mut result = BTreeMap::new();
        for person in guest_list(v)? {
            if !g || person["self"] != true {
                ensure!(
                    result
                        .insert(mail(person, g)?.to_lowercase(), person.clone())
                        .is_none(),
                    "Repeated guest."
                );
            }
        }
        Ok(result)
    };
    let (want, got) = (select(expected)?, select(read)?);
    Ok(want.len() == got.len()
        && want.iter().all(|(address, person)| {
            got.get(address).is_some_and(|current| {
                [
                    "responseStatus",
                    "optional",
                    "resource",
                    "additionalGuests",
                    "comment",
                    "type",
                    "status",
                ]
                .iter()
                .all(|key| person.get(*key).is_none_or(|v| current[*key] == *v))
            })
        }))
}

impl PreparedOwner<'_> {
    pub fn original(&self) -> Option<&Event> {
        self.original.as_ref()
    }
    pub fn projected(&self) -> &Event {
        &self.projected
    }
    pub fn recipients(&self) -> &[String] {
        &self.notify
    }
    pub fn fingerprint(&self) -> String {
        hash(&json!([
            self.api.kind,
            self.calendar,
            self.original,
            self.body,
            self.notify,
            self.action
        ]))
    }
    fn write(&self) -> Result<http::Reply> {
        let g = self.api.kind == ProviderKind::Google;
        let mut url = match &self.original {
            Some(e) => cloud::event_url(self.api, self.api.kind, &self.calendar, &e.remote_id)?,
            None => cloud::collection(self.api, self.api.kind, &self.calendar, "events")?,
        };
        if g {
            url.query_pairs_mut().extend_pairs([
                (
                    "sendUpdates",
                    if self.notify.is_empty() {
                        "none"
                    } else {
                        "all"
                    },
                ),
                ("supportsAttachments", "true"),
                ("conferenceDataVersion", "1"),
            ]);
        }
        let method = match (&self.action, g, self.original.is_some()) {
            (Action::Reply(answer), false, true) => {
                let command = match answer.as_str() {
                    "accepted" => "accept",
                    "tentative" => "tentativelyAccept",
                    "declined" => "decline",
                    _ => bail!("Unknown reply."),
                };
                url.path_segments_mut()
                    .map_err(|_| anyhow::anyhow!("Invalid response path."))?
                    .push(command);
                Method::POST
            }
            (Action::Cancel, false, true) => Method::DELETE,
            (_, _, true) => Method::PATCH,
            (_, _, false) => Method::POST,
        };
        let mut request = self.api.request(method, url)?;
        if !g {
            request = request.header("Prefer", cloud::PREFER);
        }
        if let Some(e) = &self.original {
            request = request.header("If-Match", version(e)?);
        }
        if !g && self.action == Action::Cancel {
            self.api.send_mutation(request)
        } else {
            self.api.send_mutation(request.json(&self.body))
        }
    }
    fn verify_cancel(&self, accepted: bool) -> Result<bool> {
        let id = &self
            .original
            .as_ref()
            .context("Cancellation without an original")?
            .remote_id;
        let response = cloud::get(
            self.api,
            cloud::event_url(self.api, self.api.kind, &self.calendar, id)?,
        )?;
        if self.api.kind == ProviderKind::Outlook && matches!(response.status.as_u16(), 404 | 410) {
            // Absence alone cannot resolve a lost cancellation reply.
            return Ok(accepted);
        }
        let tombstone = response.json()?;
        Ok(tombstone["id"] == *id
            && if self.api.kind == ProviderKind::Google {
                tombstone["status"] == "cancelled"
                    && (tombstone["etag"].is_null() || tombstone["etag"] != self.before["etag"])
            } else {
                tombstone["isCancelled"] == true
            })
    }
    fn check(&self, reply: Option<&Value>) -> Result<bool> {
        let g = self.api.kind == ProviderKind::Google;
        let id = if g || self.original.is_some() {
            self.projected.remote_id.clone()
        } else if let Some(id) = reply.and_then(|r| r["id"].as_str()) {
            id.to_string()
        } else {
            let rows = cloud::event_rows(
                self.api,
                self.api.kind,
                &self.calendar,
                &self.projected.span.window(),
            )?;
            let mut matches = rows
                .iter()
                .filter(|r| r["transactionId"] == self.body["transactionId"]);
            let id = http::field(matches.next().context("No confirmed creation.")?, "id")?;
            ensure!(matches.next().is_none(), "Uncertain creation.");
            id.into()
        };
        let read =
            cloud::owner_existing(self.api, &self.calendar, &id)?.context("No confirmation")?;
        let result = cloud::event(&read, self.api.kind)?;
        version(&result)?;
        ensure!(
            result.remote_id == id
                && result.mirror_key.is_none()
                && result.span == self.projected.span
                && self
                    .original
                    .as_ref()
                    .is_none_or(|e| result.etag != e.etag && result.id == e.id),
            "Readback disagreed."
        );
        if read["attendeesOmitted"] == true
            || result.evidence.organizer.as_deref().is_none_or(|mail| {
                !self
                    .original
                    .as_ref()
                    .and_then(|e| e.evidence.organizer.as_deref())
                    .unwrap_or(&self.owner)
                    .eq_ignore_ascii_case(mail)
            })
        {
            return Ok(false);
        }
        for key in [
            "conferenceData",
            "onlineMeeting",
            "attachments",
            "hasAttachments",
            "attachments@odata.nextLink",
            "originalStartTime",
            "recurringEventId",
            "originalStart",
            "seriesMasterId",
            "recurrence",
            "body",
            "description",
        ] {
            if self.before.get(key).is_some()
                && self.body.get(key).is_none()
                && !(key == "onlineMeeting" && self.body["isOnlineMeeting"] == true)
                && self.before[key] != read[key]
            {
                return Ok(false);
            }
        }
        if let Action::Reply(answer) = &self.action {
            let me = guest_list(&read)?
                .iter()
                .filter(|item| {
                    mail(item, g).is_ok_and(|s| s.eq_ignore_ascii_case(&self.owner))
                        && (!g || item["self"] == true)
                })
                .collect::<Vec<_>>();
            if me.len() != 1
                || result.evidence.response.as_deref().map(normalized_response) != Some(answer)
            {
                return Ok(false);
            }
            if let Some(want) = self.body.get("proposedNewTime") {
                // A tentative response is not evidence that the proposed time was delivered.
                return Ok(me[0]["proposedNewTime"] == *want);
            }
            return Ok(true);
        }
        ensure!(
            if g {
                read["organizer"]["self"] == true
            } else {
                read["isOrganizer"] == true
            },
            "Organizer not confirmed."
        );
        if self.body.get("attendees").is_some() || self.original.is_some() {
            let expected = if self.body.get("attendees").is_some() {
                &self.body
            } else {
                &self.before
            };
            if !same_guests(expected, &read, g)? {
                return Ok(false);
            }
        }
        if self.body["isOnlineMeeting"] == true && video_link(&read, false).is_none() {
            return Ok(false);
        }
        for (name, want) in self.body.as_object().unwrap() {
            let exact = match name.as_str() {
                "start" | "end" => {
                    if let Some(zone) = want["timeZone"].as_str() {
                        if g {
                            read[name]["timeZone"] == zone
                        } else {
                            // Graph reads use UTC. A selected wall zone also has
                            // to survive as the event's original timezone.
                            let key = if name == "start" {
                                "originalStartTimeZone"
                            } else {
                                "originalEndTimeZone"
                            };
                            zone == "UTC" || read[key] == zone || read[name]["timeZone"] == zone
                        }
                    } else {
                        true
                    }
                }
                "attendees" => true,
                "conferenceData" => {
                    video_link(&read, true).is_some()
                        && read[name]["createRequest"]["requestId"]
                            == want["createRequest"]["requestId"]
                        && read[name]["createRequest"]["status"]["statusCode"] == "success"
                }
                "recurrence" if !g => contains_fields(&read[name], want),
                "location" if !g => read[name]["displayName"] == want["displayName"],
                "body" => {
                    cloud::note(&read, false).trim()
                        == want["content"].as_str().unwrap_or_default().trim()
                }
                "transparency" if read[name].is_null() => want == "opaque",
                "visibility" if read[name].is_null() => want == "default",
                _ => read[name] == *want,
            };
            if !exact {
                return Ok(false);
            }
        }
        Ok(true)
    }
    /// Consume the prepared change. No transport retry or automatic replay.
    pub fn commit(self) -> Result<bool> {
        let mut accepted = false;
        let reply = match self.write() {
            Ok(r)
                if matches!(
                    r.status.as_u16(),
                    400 | 401 | 403 | 404 | 405 | 410 | 412 | 415 | 422
                ) =>
            {
                bail!(
                    "The provider declined this change. Refresh and compare before trying again."
                );
            }
            Ok(r) => {
                accepted = r.status.as_u16() == 204;
                r.json().ok()
            }
            Err(_) => None,
        };
        if self.action == Action::Cancel {
            return Ok(self.verify_cancel(accepted).unwrap_or(false));
        }
        Ok(self.check(reply.as_ref()).unwrap_or(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Mock, Response, json as reply};
    const ME: &str = "me@example.invalid";
    fn lost() -> Response {
        Response(0, String::new(), vec![])
    }
    fn row(g: bool) -> Value {
        if g {
            json!({"id":"event","organizer":{"self":true,"email":ME},"etag":"\"v1\"","summary":"Original",
        "start":{"dateTime":"2027-03-16T13:00:00Z"},"end":{"dateTime":"2027-03-16T14:00:00Z"},
        "description":"<p>Preserve this</p>","attachments":[{"title":"Original file"}]})
        } else {
            json!({"id":"event","isOrganizer":true,"isAllDay":false,"organizer":{"emailAddress":{"address":ME}},"type":"singleInstance",
        "attendees":[],"@odata.etag":"W/\"v1\"","subject":"Original","hasAttachments":true,
        "body":{"contentType":"html","content":"<p>Keep this</p>"},
        "start":{"dateTime":"2027-03-16T13:00:00","timeZone":"UTC"},"end":{"dateTime":"2027-03-16T14:00:00","timeZone":"UTC"}})
        }
    }
    fn fixture(g: bool, mut responses: Vec<Response>) -> Mock {
        let mut identity = if g {
            vec![
                reply(json!({"id":ME})),
                reply(json!({"id":ME,"primary":true,"accessRole":"owner"})),
            ]
        } else {
            vec![
                reply(json!({"id":ME})),
                reply(json!({"id":ME,"mail":ME})),
                reply(json!({"id":ME,"canEdit":true,"owner":{"address":ME}})),
            ]
        };
        identity.append(&mut responses);
        Mock::new(
            if g {
                ProviderKind::Google
            } else {
                ProviderKind::Outlook
            },
            identity,
        )
    }
    fn request(cal: &OwnerCalendar<'_>, mut data: Value) -> OwnerDraft {
        data["account"] = json!("home/main");
        data["selection"] = json!(cal.selection());
        data["zone"] = json!("America/New_York");
        serde_json::from_value(data).unwrap()
    }
    #[test]
    fn owner_google_and_outlook_patch_only_intent_and_read_back_lost_reply() {
        for g in [true, false] {
            let original = row(g);
            let field = if g { "summary" } else { "subject" };
            let tag = if g { "etag" } else { "@odata.etag" };
            let mut updated = original.clone();
            updated[field] = json!("Revised");
            updated[tag] = json!("\"v2\"");
            let mock = fixture(g, vec![reply(original.clone()), lost(), reply(updated)]);
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let input = request(
                &cal,
                json!({"mode":"edit","event":"event","proof":original[tag],"notify":false,"changes":{"title":"Revised"}}),
            );
            assert!(cal.prepare(&input).unwrap().commit().unwrap());
            let seen = mock.done();
            let write = &seen[seen.len() - 2];
            assert_eq!(write.method, "PATCH");
            assert_eq!(write.header("If-Match"), original[tag].as_str());
            assert_eq!(write.json(), json!({field:"Revised"}));
            assert_eq!(seen.last().unwrap().method, "GET");
        }
    }
    #[test]
    fn owner_google_response_changes_only_self() {
        let mut before = row(true);
        before["organizer"] = json!({"email":"host@example.invalid"});
        before["attendees"] = json!([{"self":true,"email":ME,"responseStatus":"needsAction"},{"email":"guest@example.invalid"}]);
        let mut after = before.clone();
        after["attendees"][0]["responseStatus"] = json!("accepted");
        after["etag"] = json!("\"v2\"");
        let mock = fixture(true, vec![reply(before), lost(), reply(after)]);
        let cal = mock.provider.checked_owner(ME, ME).unwrap();
        let input = request(
            &cal,
            json!({"mode":"respond","event":"event","proof":"\"v1\"","notify":true,"response":"accepted"}),
        );
        assert!(cal.prepare(&input).unwrap().commit().unwrap());
        let seen = mock.done();
        assert_eq!(
            seen[3].json(),
            json!({"attendeesOmitted":true,"attendees":[{"email":ME,"responseStatus":"accepted"}]})
        );
        assert!(seen[3].path.contains("sendUpdates=all"));
    }
    #[test]
    fn owner_refuses_mismatched_principal_permission_copy_stale_and_attendee_escalation() {
        let mock = Mock::new(
            ProviderKind::Google,
            vec![reply(json!({"id":"other@example.invalid"}))],
        );
        assert!(mock.provider.checked_owner(ME, ME).is_err());
        mock.done();
        let mock = Mock::new(
            ProviderKind::Google,
            vec![
                reply(json!({"id":ME})),
                reply(json!({"id":ME,"primary":true,"accessRole":"reader"})),
            ],
        );
        assert!(mock.provider.checked_owner(ME, ME).is_err());
        mock.done();
        for change in [
            json!({"etag":"\"other\""}),
            json!({"organizer":{"email":"other@example.invalid"}}),
            json!({"extendedProperties":{"private":{"scsMirrorKey":"copy"}}}),
            json!({"locked":true}),
        ] {
            let mut original = row(true);
            original
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            let mock = fixture(true, vec![reply(original)]);
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let input = request(
                &cal,
                json!({"mode":"edit","event":"event","proof":"\"v1\"","notify":false,"changes":{"title":"Revised"}}),
            );
            assert!(cal.prepare(&input).is_err());
            assert!(mock.done().iter().all(|r| r.method == "GET"));
        }
    }
    #[test]
    fn owner_condition_failure_and_ambiguous_mismatch_never_resubmit() {
        for responses in [
            vec![reply(row(true)), Response(412, String::new(), vec![])],
            vec![reply(row(true)), lost(), reply(row(true))],
        ] {
            let mock = fixture(true, responses);
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let input = request(
                &cal,
                json!({"mode":"edit","event":"event","proof":"\"v1\"","notify":false,"changes":{"title":"Changed"}}),
            );
            assert!(!cal.prepare(&input).unwrap().commit().unwrap_or(false));
            assert_eq!(
                mock.done().iter().filter(|r| r.method == "PATCH").count(),
                1
            );
        }
    }
    fn guest(g: bool, email: &str) -> Value {
        if g {
            json!({"email":email})
        } else {
            json!({"emailAddress":{"address":email},"type":"required"})
        }
    }
    fn tag(g: bool) -> &'static str {
        if g { "etag" } else { "@odata.etag" }
    }
    fn change(cal: &OwnerCalendar<'_>, before: &Value, mode: &str, changes: Value) -> OwnerDraft {
        request(
            cal,
            json!({"mode":mode,"event":before["id"],"proof":before[tag(cal.google())],"notify":true,"changes":changes}),
        )
    }
    #[test]
    fn guest_edit_preserves_retained_responses_and_notifies_removed_and_new_guests() {
        let kept = "kept@example.invalid";
        let removed = "old@example.invalid";
        let added = "new@example.invalid";
        for g in [true, false] {
            let mut person = guest(g, kept);
            if g {
                person["optional"] = json!(true);
                person["responseStatus"] = json!("accepted");
                person["comment"] = json!("A note");
            } else {
                person["type"] = json!("optional");
                person["status"] = json!({"response":"accepted"});
            }
            let mut before = row(g);
            before["attendees"] = json!([person, guest(g, removed)]);
            let mut after = before.clone();
            after[tag(g)] = json!("\"v2\"");
            after["attendees"] = json!([person, guest(g, added)]);
            let mock = fixture(g, vec![reply(before.clone()), lost(), reply(after.clone())]);
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let draft = change(
                &cal,
                &before,
                "edit",
                json!({"guests":[kept.to_uppercase(),added]}),
            );
            let prepared = cal.prepare(&draft).unwrap();
            assert_eq!(prepared.recipients(), [kept, removed, added]);
            assert!(prepared.commit().unwrap());
            let calls = mock.done();
            let patch = &calls[calls.len() - 2];
            assert_eq!(patch.method, "PATCH");
            assert_eq!(patch.header("If-Match"), before[tag(g)].as_str());
            assert_eq!(patch.json(), json!({"attendees":[person,guest(g,added)]}));
            if g {
                assert!(patch.path.contains("sendUpdates=all"));
            }
            after["attendees"][0] = guest(g, kept);
            assert!(!same_guests(&patch.json(), &after, g).unwrap());
        }
    }
    #[test]
    fn occurrence_identity_survives_move_and_different_original_start_is_rejected() {
        for g in [true, false] {
            for substituted in [false, true] {
                let mut before = row(g);
                if g {
                    before["recurringEventId"] = json!("series");
                    before["originalStartTime"] = before["start"].clone();
                } else {
                    before["seriesMasterId"] = json!("series");
                    before["type"] = json!("occurrence");
                    before["originalStart"] = json!("2027-03-16T13:00:00Z");
                }
                let mut after = before.clone();
                after[tag(g)] = json!("\"v2\"");
                let dates = if g {
                    json!([{"dateTime":"2027-03-16T15:00:00Z"},{"dateTime":"2027-03-16T16:00:00Z"}])
                } else {
                    after["isAllDay"] = json!(false);
                    after["type"] = json!("exception");
                    json!([{"dateTime":"2027-03-16T15:00:00","timeZone":"UTC"},{"dateTime":"2027-03-16T16:00:00","timeZone":"UTC"}])
                };
                after["start"] = dates[0].clone();
                after["end"] = dates[1].clone();
                if substituted {
                    if g {
                        after["originalStartTime"] = after["start"].clone();
                    } else {
                        after["originalStart"] = json!("2027-03-16T15:00:00Z");
                    }
                }
                let mock = fixture(g, vec![reply(before.clone()), lost(), reply(after)]);
                let cal = mock.provider.checked_owner(ME, ME).unwrap();
                let mut draft = change(
                    &cal,
                    &before,
                    "edit",
                    json!({"when":{"day":false,"start":"2027-03-16 11:00","end":"2027-03-16 12:00"}}),
                );
                draft.notify = false;
                assert_eq!(cal.prepare(&draft).unwrap().commit().unwrap(), !substituted);
                assert_eq!(
                    mock.done().iter().filter(|c| c.method == "PATCH").count(),
                    1
                );
            }
        }
    }
    #[test]
    fn cancellation_is_conditional_and_absence_alone_never_confirms_a_lost_reply() {
        for g in [true, false] {
            for lost_reply in [true, false] {
                let mut before = row(g);
                before["attendees"] = json!([guest(g, "guest@example.invalid")]);
                let reply_status = if lost_reply {
                    lost()
                } else {
                    Response(204, String::new(), vec![])
                };
                let readback = if g {
                    reply(json!({"id":"event","status":"cancelled","etag":"\"v2\""}))
                } else {
                    Response(404, String::new(), vec![])
                };
                let mock = fixture(g, vec![reply(before.clone()), reply_status, readback]);
                let cal = mock.provider.checked_owner(ME, ME).unwrap();
                let draft = change(&cal, &before, "cancel", json!({"confirm":true}));
                assert_eq!(
                    cal.prepare(&draft).unwrap().commit().unwrap(),
                    g || !lost_reply
                );
                let calls = mock.done();
                let write = &calls[calls.len() - 2];
                assert_eq!(write.header("If-Match"), before[tag(g)].as_str());
                if g {
                    assert_eq!(write.json(), json!({"status":"cancelled"}));
                    assert!(write.path.contains("sendUpdates=all"));
                } else {
                    assert_eq!(write.method, "DELETE");
                    assert!(write.body.is_empty());
                }
            }
        }
    }
    fn outlook_invitation() -> Value {
        let mut data = row(false);
        data["isOrganizer"] = json!(false);
        data["organizer"] = json!({"emailAddress":{"address":"host@example.invalid"}});
        data["attendees"] = json!([guest(false, ME)]);
        data["responseStatus"] = json!({"response":"notResponded"});
        data["allowNewTimeProposals"] = json!(true);
        data
    }
    #[test]
    fn outlook_replies_and_proposals_require_independent_readback() {
        for (state, path) in [
            ("accepted", "accept"),
            ("tentative", "tentativelyAccept"),
            ("declined", "decline"),
            ("propose", "tentativelyAccept"),
            ("proposal-missing", "tentativelyAccept"),
        ] {
            let before = outlook_invitation();
            let mut after = before.clone();
            after["@odata.etag"] = json!("W/\"v2\"");
            after["responseStatus"]["response"] = json!(if path == "tentativelyAccept" {
                "tentativelyAccepted"
            } else {
                state
            });
            let proposed = json!({"start":{"timeZone":"UTC","dateTime":"2027-03-16T15:00:00"},"end":{"timeZone":"UTC","dateTime":"2027-03-16T16:00:00"}});
            if state == "propose" {
                after["attendees"][0]["proposedNewTime"] = proposed.clone();
            }
            let mock = fixture(false, vec![reply(before.clone()), lost(), reply(after)]);
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let proposing = state.starts_with("propos");
            let mut draft = change(
                &cal,
                &before,
                if proposing { "propose" } else { "respond" },
                if proposing {
                    json!({"when":{"start":"2027-03-16 11:00","end":"2027-03-16 12:00","day":false}})
                } else {
                    Value::Null
                },
            );
            draft.response = Some(if proposing { "tentative" } else { state }.into());
            let submit = cal.prepare(&draft).unwrap();
            assert_eq!(submit.recipients(), ["host@example.invalid"]);
            assert_eq!(submit.commit().unwrap(), state != "proposal-missing");
            let calls = mock.done();
            let action = &calls[calls.len() - 2];
            assert_eq!(action.method, "POST");
            assert!(action.path.ends_with(&format!("/event/{path}")));
            assert_eq!(action.header("If-Match"), Some("W/\"v1\""));
            assert_eq!(
                action.json(),
                if proposing {
                    json!({"proposedNewTime":proposed,"sendResponse":true})
                } else {
                    json!({"sendResponse":true})
                }
            );
        }
    }
    #[test]
    fn organizer_and_event_restrictions_cannot_be_bypassed_by_a_modified_request() {
        for mut before in [outlook_invitation(), row(false)] {
            before["allowNewTimeProposals"] = json!(false);
            let mock = fixture(
                false,
                vec![
                    reply(before.clone()),
                    reply(before.clone()),
                    reply(before.clone()),
                ],
            );
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let mut draft = change(
                &cal,
                &before,
                "propose",
                json!({"when":{"day":false,"start":"2027-03-16 10:30","end":"2027-03-16 11:00"}}),
            );
            draft.response = Some("tentative".into());
            assert!(cal.prepare(&draft).is_err());
            let cancel = change(&cal, &before, "cancel", json!({"confirm":false}));
            assert!(cal.prepare(&cancel).is_err());
            let edit = change(
                &cal,
                &before,
                "edit",
                json!({"notes":"Replace HTML","guests":["someone@example.invalid"]}),
            );
            assert!(cal.prepare(&edit).is_err());
            assert!(mock.done().iter().all(|c| c.method == "GET"));
        }
    }
    #[test]
    fn recurrence_keeps_local_time_and_refuses_an_invalid_later_occurrence() {
        for g in [true, false] {
            let mock = fixture(g, vec![]);
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let series = |start: &str, end: &str| {
                request(
                    &cal,
                    json!({"mode":"create","guests":[],"nonce":"aa".repeat(16),"notify":false,
            "changes":{"title":"Reading","when":{"day":false,"start":start,"end":end},"event_zone":"America/New_York",
            "repeat":{"frequency":"weekly","count":3}}}),
                )
            };
            let change = series("2027-03-07 09:00", "2027-03-07 10:00");
            let prepared = cal.prepare(&change).unwrap();
            assert_eq!(prepared.body["start"]["timeZone"], "America/New_York");
            if g {
                assert_eq!(
                    prepared.body["recurrence"],
                    json!(["RRULE:FREQ=WEEKLY;COUNT=3"])
                );
            } else {
                assert_eq!(
                    prepared.body["recurrence"]["pattern"]["daysOfWeek"],
                    json!(["sunday"])
                );
                assert_eq!(
                    prepared.body["recurrence"]["range"]["numberOfOccurrences"],
                    3
                );
            }
            assert!(
                cal.prepare(&series("2027-03-07 02:30", "2027-03-07 03:30"))
                    .is_err()
            );
            assert!(
                cal.prepare(&series("2027-10-31 01:15", "2027-10-31 02:15"))
                    .is_err()
            );
            assert!(mock.done().iter().all(|c| c.method == "GET"));
        }
    }
    fn march_window() -> Window {
        Window {
            start: "2027-03-16T04:00:00Z".parse().unwrap(),
            end: "2027-03-17T04:00:00Z".parse().unwrap(),
        }
    }
    #[test]
    fn owner_google_refresh_abandons_both_partial_results_and_rebuilds_after_expiry() {
        let mut newer = row(true);
        newer["summary"] = json!("Rebuilt");
        newer["etag"] = json!("\"revision\"");
        let mock = fixture(
            true,
            vec![
                reply(json!({"items":[row(true)],"nextSyncToken":"initial"})),
                reply(json!({"items":[row(true)],"nextSyncToken":"untrusted"})),
                reply(
                    json!({"items":[{"id":"event","status":"cancelled"}],"nextPageToken":"second"}),
                ),
                Response(410, String::new(), vec![]),
                reply(json!({"items":[],"nextPageToken":"again"})),
                reply(json!({"items":[newer],"nextSyncToken":"clean"})),
                reply(json!({"items":[],"nextSyncToken":"different-window"})),
            ],
        );
        let cal = mock.provider.checked_owner(ME, ME).unwrap();
        let mut prior = json!({});
        let w = march_window();
        let initial = cal
            .refreshed_events(&w, chrono_tz::UTC, &Value::Null, &mut prior)
            .unwrap();
        assert_eq!(initial[0].0.title, "Original");
        let mut next = json!({});
        let rebuilt = cal
            .refreshed_events(&w, chrono_tz::UTC, &prior, &mut next)
            .unwrap();
        assert_eq!(rebuilt[0].0.title, "Rebuilt");
        assert_eq!(next.as_object().unwrap().values().next().unwrap(), "clean");
        let mut different = w.clone();
        different.end += chrono::TimeDelta::days(1);
        let mut second = json!({});
        assert!(
            cal.refreshed_events(&different, chrono_tz::UTC, &next, &mut second)
                .unwrap()
                .is_empty()
        );
        assert_ne!(
            next.as_object().unwrap().keys().next(),
            second.as_object().unwrap().keys().next()
        );
        let requests = mock.done();
        assert!(requests.iter().all(|r| r.method == "GET"));
        assert!(
            requests[4].path.contains("syncToken=initial") && !requests[4].path.contains("timeMin")
        );
        assert!(requests[5].path.contains("pageToken=second"));
        assert!(requests[6].path.contains("timeMin=") && !requests[6].path.contains("syncToken="));
        assert!(requests[7].path.contains("pageToken=again"));
        assert!(!requests[8].path.contains("syncToken="));
    }
    #[test]
    fn outlook_refresh_follows_scoped_deltas_and_rereads_racing_removal() {
        let mut event = row(false);
        event["attachments"] =
            json!([{"id":"file","name":"Score.pdf","contentType":"application/pdf"}]);
        let url = format!("$ORIGIN/me/calendars/{ME}/calendarView/delta");
        let mock = fixture(
            false,
            vec![
                reply(json!({"value":[event]})),
                reply(json!({"value":[event],"@odata.nextLink":format!("{url}?$skiptoken=more")})),
                reply(json!({"value":[],"@odata.deltaLink":format!("{url}?$deltatoken=cursor")})),
                reply(json!({"value":[event]})),
                reply(
                    json!({"value":[{"id":"event","@removed":{"reason":"deleted"}}],"@odata.deltaLink":format!("{url}?$deltatoken=now")}),
                ),
                reply(json!({"value":[]})),
            ],
        );
        let cal = mock.provider.checked_owner(ME, ME).unwrap();
        let w = march_window();
        let mut prior = json!({});
        let rows = cal
            .refreshed_events(&w, chrono_tz::UTC, &Value::Null, &mut prior)
            .unwrap();
        assert_eq!(rows[0].1["details"]["files"][0]["name"], "Score.pdf");
        let mut next = json!({});
        assert!(
            cal.refreshed_events(&w, chrono_tz::UTC, &prior, &mut next)
                .unwrap()
                .is_empty()
        );
        assert_eq!(next, json!({}));
        let requests = mock.done();
        assert!(
            requests[3].path.contains("attachments") && !requests[3].path.contains("contentBytes")
        );
        assert!(
            requests[4]
                .path
                .contains("calendarView/delta?startDateTime=")
        );
        assert!(requests[5].path.contains("$skiptoken=more"));
        assert!(requests[7].path.contains("$deltatoken=cursor"));
        assert!(requests[8].path.contains("calendarView?startDateTime="));
    }
    #[test]
    fn unsupported_metadata_falls_back_and_foreign_delta_links_never_receive_credentials() {
        let mock = fixture(
            false,
            vec![
                Response(400, String::new(), vec![]),
                reply(json!({"value":[row(false)]})),
                reply(
                    json!({"value":[],"@odata.nextLink":"https://attacker.example.invalid/collect?$skiptoken=secret"}),
                ),
                reply(json!({"value":[row(false)]})),
            ],
        );
        let cal = mock.provider.checked_owner(ME, ME).unwrap();
        let mut cursor = json!({});
        let rows = cal
            .refreshed_events(&march_window(), chrono_tz::UTC, &Value::Null, &mut cursor)
            .unwrap();
        assert_eq!(rows[0].0.title, "Original");
        assert_eq!(cursor, json!({}));
        let requests = mock.done();
        assert!(!requests[4].path.contains("attachments"));
        assert!(requests.iter().all(|r| !r.path.contains("secret")));
    }
    #[test]
    fn meeting_creation_needs_capability_and_independently_verified_link() {
        for g in [true, false] {
            for pending in [true, false] {
                let original = row(g);
                let mut saved = original.clone();
                saved[tag(g)] = json!("\"v2\"");
                if g {
                    let selection = hash(&json!(["owner-v1", ProviderKind::Google, ME, ME, ME]));
                    let id = hash(&json!([selection, null, "event", original[tag(g)]]));
                    saved["conferenceData"] = json!({"createRequest":{"requestId":id,"status":{"statusCode":if pending{"pending"}else{"success"}}},"entryPoints":[{"entryPointType":"video","uri":"https://meet.example.invalid/conf"}]});
                } else {
                    saved["isOnlineMeeting"] = json!(true);
                    saved["onlineMeetingProvider"] = json!("teamsForBusiness");
                    if !pending {
                        saved["onlineMeeting"] =
                            json!({"joinUrl":"https://meet.example.invalid/conf"});
                    }
                }
                let mock = fixture(
                    g,
                    vec![
                        reply(original.clone()),
                        reply(original.clone()),
                        lost(),
                        reply(saved),
                    ],
                );
                let mut cal = mock.provider.checked_owner(ME, ME).unwrap();
                let mut draft = change(&cal, &original, "edit", json!({"conference":true}));
                draft.notify = false;
                assert!(cal.prepare(&draft).is_err());
                cal.conference = true;
                assert_eq!(cal.prepare(&draft).unwrap().commit().unwrap(), !pending);
                assert_eq!(
                    mock.done().iter().filter(|r| r.method == "PATCH").count(),
                    1
                );
            }
        }
    }
    #[test]
    fn unchanged_attachment_count_does_not_mask_changed_file_identity() {
        let mut original = row(false);
        original["attachments"] =
            json!([{"id":"first","name":"Notes.pdf","contentType":"application/pdf"}]);
        let mut saved = original.clone();
        saved["@odata.etag"] = json!("\"v2\"");
        saved["subject"] = json!("Edited");
        saved["attachments"][0]["id"] = json!("second");
        let mock = fixture(false, vec![reply(original.clone()), lost(), reply(saved)]);
        let cal = mock.provider.checked_owner(ME, ME).unwrap();
        let mut draft = change(&cal, &original, "edit", json!({"title":"Edited"}));
        draft.notify = false;
        assert!(!cal.prepare(&draft).unwrap().commit().unwrap());
        let requests = mock.done();
        assert!(requests[3].path.contains("attachments"));
        assert!(requests[5].path.contains("attachments"));
        assert_eq!(requests[4].json(), json!({"subject":"Edited"}));
        assert!(rich(&json!({"bodyPreview":"Only part of a note"}), false));
    }
    #[test]
    fn owner_creation_is_read_back_by_stable_identity_without_replay() {
        for g in [true, false] {
            let nonce = "ab".repeat(16);
            let mut saved = row(g);
            let mut script = vec![lost()];
            if g {
                saved["id"] = json!(format!("ec{nonce}"));
            } else {
                saved["transactionId"] = json!(uuid::Uuid::parse_str(&nonce).unwrap().to_string());
                saved["isAllDay"] = json!(false);
                script.push(reply(json!({"value":[saved]})));
            }
            script.push(reply(saved));
            let mock = fixture(g, script);
            let cal = mock.provider.checked_owner(ME, ME).unwrap();
            let input = request(
                &cal,
                json!({"mode":"create","notify":false,"nonce":nonce,"guests":[],"changes":{"title":"Original","when":{"start":"2027-03-16 09:00","end":"2027-03-16 10:00","day":false}}}),
            );
            assert!(cal.prepare(&input).unwrap().commit().unwrap());
            let seen = mock.done();
            assert_eq!(seen.iter().filter(|r| r.method == "POST").count(), 1);
            assert_eq!(seen.last().unwrap().method, "GET");
        }
    }
}
