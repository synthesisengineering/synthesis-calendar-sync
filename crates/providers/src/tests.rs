use super::*;
use crate::http::{Api, Auth};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use url::Url;

const KEY: &str = "scs1-0123456789abcdef01234567-0123456789abcdef0123456789abcdef";
const PROP: &str = "String {968abf35-1da6-47b7-b85a-d1d680e78564} Name SynthesisCalendarSyncKey";

pub(super) struct Response(
    pub(super) u16,
    pub(super) String,
    pub(super) Vec<(String, String)>,
);
fn raw(status: u16, body: &str) -> Response {
    Response(status, body.to_owned(), vec![])
}
pub(super) fn json(body: Value) -> Response {
    raw(200, &body.to_string())
}
fn version(body: &str, etag: &str) -> Response {
    Response(200, body.into(), vec![("ETag".into(), etag.into())])
}

#[derive(Debug)]
pub(super) struct Request {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: String,
}
impl Request {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub(super) fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

fn read_request(stream: &TcpStream) -> Request {
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let bits: Vec<_> = line.split_whitespace().collect();
    let (method, path) = (bits[0].to_owned(), bits[1].to_owned());
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':').unwrap();
        headers.push((k.into(), v.trim().to_owned()));
    }
    let mut req = Request {
        method,
        path,
        headers,
        body: String::new(),
    };
    let size = req.header("Content-Length").unwrap_or("0").parse().unwrap();
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).unwrap();
    req.body = String::from_utf8(bytes).unwrap();
    req
}

pub(super) struct Mock {
    pub provider: Provider,
    pub root: String,
    lifetime: Sender<()>,
    expected: usize,
    worker: JoinHandle<Vec<Request>>,
}

impl Mock {
    pub fn new(kind: ProviderKind, responses: Vec<Response>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let root = format!("http://{}/", listener.local_addr().unwrap());
        let address = root.trim_end_matches('/').to_owned();
        let expected = responses.len();
        let (lifetime, finished) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut seen = Vec::new();
            for Response(status, body, headers) in responses {
                let mut client = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(e) => panic!("Fixture could not accept a request: {e}"),
                    }
                    // A browser sign-in may take time before its first token request.
                    if finished.recv_timeout(Duration::from_millis(5))
                        != Err(RecvTimeoutError::Timeout)
                    {
                        return seen;
                    }
                };
                client.set_nonblocking(false).unwrap();
                seen.push(read_request(&client));
                if status == 0 {
                    // Simulate an accepted request whose reply never reaches the client.
                    continue;
                }
                let body = body.replace("$ORIGIN", &address);
                let mut response = Vec::new();
                write!(
                    response,
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n",
                    body.len()
                )
                .unwrap();
                for (name, value) in headers {
                    write!(response, "{name}: {value}\r\n").unwrap();
                }
                write!(response, "\r\n{body}").unwrap();
                client.write_all(&response).unwrap();
                // Dropping this connection completes the response. A caller that
                // already consumed it may have closed the socket on its side.
            }
            seen
        });
        let auth = if kind == ProviderKind::Icloud {
            Auth::Basic("reader@example.invalid".into(), "fixture".into())
        } else {
            Auth::Bearer("test-token".into())
        };
        let api = Api {
            write_guard: None,
            root: Url::parse(&root).unwrap(),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            auth,
            kind,
        };
        Self {
            provider: Provider { api, kind },
            root,
            lifetime,
            expected,
            worker,
        }
    }
    pub fn done(self) -> Vec<Request> {
        drop(self.lifetime);
        let seen = self.worker.join().unwrap();
        assert_eq!(
            seen.len(),
            self.expected,
            "Missing HTTP request, observed {seen:?}"
        );
        seen
    }
}

fn window() -> Window {
    Window {
        start: "2027-03-14T00:00:00Z".parse().unwrap(),
        end: "2027-03-19T00:00:00Z".parse().unwrap(),
    }
}
fn mirror() -> Mirror {
    Mirror {
        mobile_link: None,
        key: KEY.into(),
        title: "May book over — focus time".into(),
        span: Span::Timed {
            start: "2027-03-16T13:00:00Z".parse().unwrap(),
            end: "2027-03-16T14:00:00Z".parse().unwrap(),
        },
    }
}
fn previous() -> Receipt {
    Receipt {
        id: "target-id".into(),
        etag: "\"a\"".into(),
    }
}
fn gevent() -> Value {
    json!({"id":"target-id","etag":"\"a\"","summary":"May book over — focus time",
    "start":{"dateTime":"2027-03-16T13:00:00Z"},"end":{"dateTime":"2027-03-16T14:00:00Z"},
    "extendedProperties":{"private":{"scsMirrorKey":KEY}}})
}

#[test]
fn guarded_transport_distinguishes_provider_rejection_from_unknown_outcome() {
    for (code, definite) in [
        (403, true),
        (412, true),
        (429, true),
        (408, false),
        (500, false),
    ] {
        let mut mock = Mock::new(
            ProviderKind::Outlook,
            vec![json(json!({"value":[]})), raw(code, "{}")],
        );
        mock.provider.set_write_guard(std::rc::Rc::new(|| Ok(())));
        let error = mock.provider.put("office", &mirror(), None).unwrap_err();
        assert_eq!(definite_write_rejection(&error), definite);
        assert_eq!(
            mock.done()
                .iter()
                .map(|r| r.method.as_str())
                .collect::<Vec<_>>(),
            ["GET", "POST"]
        );
    }
    let mut mock = Mock::new(ProviderKind::Google, vec![json(json!({"items":[]}))]);
    mock.provider
        .set_write_guard(std::rc::Rc::new(|| anyhow::bail!("Lease expired")));
    assert!(
        mock.provider
            .put("studio", &mirror(), None)
            .unwrap_err()
            .to_string()
            .contains("Lease expired")
    );
    assert_eq!(mock.done().len(), 1);
}
fn mevent() -> Value {
    json!({"id":"target-id","@odata.etag":"\"a\"","subject":"May book over — focus time",
    "start":{"dateTime":"2027-03-16T13:00:00","timeZone":"UTC"},"end":{"dateTime":"2027-03-16T14:00:00","timeZone":"UTC"},
    "singleValueExtendedProperties":[{"id":PROP,"value":KEY}]})
}

#[test]
fn google_calendar_acl_and_paging() {
    let server = Mock::new(
        ProviderKind::Google,
        vec![
            json(
                json!({"items":[{"id":"a","summary":"Desk","accessRole":"owner"}],"nextPageToken":"next"}),
            ),
            json(json!({"items":[{"id":"b","summary":"Team","accessRole":"reader"}]})),
            json(
                json!({"items":[{"role":"owner","scope":{"type":"user","value":"Owner@example.invalid"}},{"role":"freeBusyReader","scope":{"type":"default"}}]}),
            ),
            json(
                json!({"items":[{"role":"reader","scope":{"type":"group","value":"group@example.invalid"}}]}),
            ),
        ],
    );
    let calendars = server.provider.calendars().unwrap();
    assert_eq!(
        calendars[0].audience,
        Audience::Readers(vec!["owner@example.invalid".into()])
    );
    assert!(calendars[0].writable);
    assert_eq!(calendars[1].audience, Audience::Unknown);
    assert!(!calendars[1].writable);
    let requests = server.done();
    assert!(requests[1].path.contains("pageToken=next"));
}

#[test]
fn google_source_pages_recurrence_and_free() {
    let mut first = gevent();
    first["recurringEventId"] = json!("series");
    first["originalStartTime"] = json!({"dateTime":"2027-03-15T09:00:00-04:00"});
    first["attendees"] = json!([{"self":true,"responseStatus":"declined"}]);
    let second = json!({"id":"drawing","start":{"date":"2027-03-15"},"end":{"date":"2027-03-16"},"transparency":"transparent"});
    let server = Mock::new(
        ProviderKind::Google,
        vec![
            json(json!({"items":[first],"nextPageToken":"two"})),
            json(json!({"items":[second,{"status":"cancelled","id":"junk"}]})),
        ],
    );
    let events = server.provider.events("source", &window()).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].remote_id, "target-id");
    assert_ne!(events[0].id, events[0].remote_id);
    assert!(events[0].id.contains("2027-03-15"));
    assert!(events[0].declined);
    assert!(events[1].free && matches!(events[1].span, Span::AllDay { .. }));
    let req = server.done();
    assert!(req[0].path.contains("singleEvents=true"));
}

#[test]
fn outlook_pages_preserve_all_day_local_date_and_instance_identity() {
    let mut e = mevent();
    e["isAllDay"] = json!(true);
    e["seriesMasterId"] = json!("series");
    e["originalStart"] = json!("2027-03-14T15:00:00Z");
    e["start"] = json!({"dateTime":"2027-03-15T15:00:00","timeZone":"UTC"});
    e["end"] = json!({"dateTime":"2027-03-16T15:00:00","timeZone":"UTC"});
    e["originalStartTimeZone"] = json!("Tokyo Standard Time");
    e["originalEndTimeZone"] = json!("Tokyo Standard Time");
    let server = Mock::new(
        ProviderKind::Outlook,
        vec![
            json(json!({"value":[e],"@odata.nextLink":"$ORIGIN/another"})),
            json(json!({"value":[]})),
        ],
    );
    let ev = server.provider.events("folder", &window()).unwrap();
    assert_eq!(ev.len(), 1);
    assert_eq!(
        ev[0].span,
        Span::AllDay {
            start: "2027-03-16".parse().unwrap(),
            end: "2027-03-17".parse().unwrap()
        }
    );
    assert_eq!(ev[0].mirror_key.as_deref(), Some(KEY));
    assert!(ev[0].id.contains("2027-03-14"));
    let req = server.done();
    assert!(req[0].header("Prefer").unwrap().contains("ImmutableId"));
    assert_eq!(req[1].path, "/another");
}

#[test]
fn partial_source_never_becomes_a_successful_empty_snapshot() {
    let s = Mock::new(
        ProviderKind::Google,
        vec![
            json(json!({"items":[gevent()],"nextPageToken":"second"})),
            raw(403, ""),
        ],
    );
    assert!(s.provider.events("folder", &window()).is_err());
    s.done();
    let s = Mock::new(
        ProviderKind::Outlook,
        vec![json(
            json!({"value":[],"@odata.nextLink":"https://external.invalid/path"}),
        )],
    );
    assert!(s.provider.events("folder", &window()).is_err());
    assert_eq!(s.done().len(), 1);
}

#[test]
fn invented_destination_blocks_carry_guidance_in_the_native_title() {
    for kind in [ProviderKind::Google, ProviderKind::Outlook] {
        let google = kind == ProviderKind::Google;
        let title = if google { "summary" } else { "subject" };
        let list = if google { "items" } else { "value" };
        for approved in [
            "Please ask before booking",
            "Ask first — family commitment",
            "May book over — focus time",
            "Ask if needed — flexible",
            "Busy",
        ] {
            let mut block = mirror();
            block.title = approved.into();
            let mut destination = if google { gevent() } else { mevent() };
            destination[title] = json!(approved);
            let server = Mock::new(
                kind,
                vec![
                    json(json!({list:[]})),
                    json(destination.clone()),
                    json(json!({list:[destination]})),
                ],
            );
            server.provider.put("dest", &block, None).unwrap();
            let read = server.provider.events("dest", &window()).unwrap();
            let calls = server.done();
            assert_eq!(calls[1].method, "POST");
            let sent = calls[1].json();
            assert_eq!(sent[title], approved);
            assert_eq!(read.len(), 1);
            assert_eq!(read[0].title, approved);
            assert_eq!(read[0].span, block.span);
            assert!(!read[0].free);
            for key in ["attendees", "description", "location", "body"] {
                assert!(sent.get(key).is_none());
            }
            if google {
                assert_eq!(sent["transparency"], "opaque");
                assert!(calls[1].path.contains("sendUpdates=none"));
            } else {
                assert_eq!(sent["showAs"], "busy");
            }
        }
    }
}

#[test]
fn both_cloud_providers_create_recover_and_adopt_without_duplicate() {
    for kind in [ProviderKind::Google, ProviderKind::Outlook] {
        let g = kind == ProviderKind::Google;
        let mut same = if g { gevent() } else { mevent() };
        let list = if g { "items" } else { "value" };
        same["id"] = json!("new-id");
        let s = Mock::new(
            kind,
            vec![
                raw(404, ""),
                json(json!({list:[]})),
                json(same.clone()),
                json(json!({list:[same]})),
            ],
        );
        let receipt = s
            .provider
            .put("dest", &mirror(), Some(&previous()))
            .unwrap();
        assert_eq!(receipt.id, "new-id");
        assert_eq!(s.provider.put("dest", &mirror(), None).unwrap(), receipt);
        let req = s.done();
        assert_eq!(req.iter().filter(|r| r.method == "POST").count(), 1);
        let created = req[2].json();
        assert!(created.get("attendees").is_none());
        assert!(created.get("description").is_none());
        if g {
            assert_eq!(
                created["extendedProperties"]["private"]["scsMirrorKey"],
                KEY
            );
            assert!(req[2].path.contains("sendUpdates=none"));
        } else {
            assert_eq!(created["singleValueExtendedProperties"][0]["value"], KEY);
            assert!(created["transactionId"].is_string());
        }
    }
}

#[test]
fn cloud_writes_recheck_ownership_and_version() {
    for kind in [ProviderKind::Google, ProviderKind::Outlook] {
        let mut source = if kind == ProviderKind::Google {
            gevent()
        } else {
            mevent()
        };
        source["attendees"] = json!([{"address":"guest@example.invalid"}]);
        let mut foreign = source.clone();
        foreign["attendees"] = json!([]);
        foreign["singleValueExtendedProperties"] = json!([]);
        foreign["extendedProperties"] = Value::Null;
        let s = Mock::new(kind, vec![json(source), json(foreign), raw(403, "")]);
        assert!(s.provider.remove("dest", KEY, &previous()).is_err());
        assert!(
            s.provider
                .put("dest", &mirror(), Some(&previous()))
                .is_err()
        );
        assert!(
            s.provider
                .put("dest", &mirror(), Some(&previous()))
                .is_err()
        );
        assert!(s.done().iter().all(|r| r.method == "GET"));
    }
}

#[test]
fn cloud_redact_changes_only_title_at_current_version_and_never_recreates() {
    for kind in [ProviderKind::Google, ProviderKind::Outlook] {
        let (mut prior, label, etag) = if kind == ProviderKind::Google {
            (gevent(), "summary", "etag")
        } else {
            (mevent(), "subject", "@odata.etag")
        };
        prior[etag] = json!("\"current\"");
        let mut after = prior.clone();
        after[label] = json!("Busy");
        after[etag] = json!("\"new\"");
        let s = Mock::new(kind, vec![json(prior), json(after), raw(410, "")]);
        assert_eq!(
            s.provider
                .redact("dest", KEY, &previous())
                .unwrap()
                .unwrap()
                .etag,
            "\"new\""
        );
        assert!(
            s.provider
                .redact("dest", KEY, &previous())
                .unwrap()
                .is_none()
        );
        let req = s.done();
        assert_eq!(req[1].method, "PATCH");
        assert_eq!(req[1].header("If-Match"), Some("\"current\""));
        assert_eq!(req[1].json(), json!({label:"Busy"}));
    }
}

fn multistat(rows: &str) -> String {
    format!(
        r#"<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">{rows}</D:multistatus>"#
    )
}
fn props(href: &str, p: &str) -> String {
    format!(
        "<D:response><D:href>{href}</D:href><D:propstat><D:prop>{p}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
    )
}
fn ics(events: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//fixture//EN\r\n{events}END:VCALENDAR\r\n"
    )
}
fn vevent(p: &str) -> String {
    format!("BEGIN:VEVENT\r\n{p}\r\nEND:VEVENT\r\n")
}
fn dav_owned() -> String {
    ics(&vevent(&format!(
        "UID:owned\r\nDTSTART:20270316T130000Z\r\nDTEND:20270316T140000Z\r\nSUMMARY:May book over — focus time\r\nX-SYNTHESIS-CALENDAR-SYNC:{KEY}\r\nX-LOCAL-COLOR:blue"
    )))
}

#[test]
fn caldav_discovers_privileges_and_consumes_expanded_exceptions() {
    let principal = multistat(&props(
        "/",
        "<D:current-user-principal><D:href>/u/</D:href></D:current-user-principal>",
    ));
    let home = multistat(&props(
        "/u/",
        "<C:calendar-home-set><D:href>/cal/</D:href></C:calendar-home-set>",
    ));
    let calendars = multistat(&props(
        "/cal/home/",
        "<D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Home</D:displayname><D:current-user-privilege-set><D:privilege><D:write/></D:privilege></D:current-user-privilege-set>",
    ));
    let recurring = ics(&vevent(
        "UID:series\r\nRECURRENCE-ID:20270315T090000Z\r\nDTSTART:20270316T130000Z\r\nDURATION:PT1H\r\nATTENDEE;PARTSTAT=DECLINED:mailto:reader@example.invalid\r\nSUMMARY:Flora\\, design",
    ));
    let report = multistat(&props(
        "/cal/home/fixture.ics",
        &format!(
            "<D:getetag>\"etag\"</D:getetag><C:calendar-data><![CDATA[{recurring}]]></C:calendar-data>"
        ),
    ));
    let s = Mock::new(
        ProviderKind::Icloud,
        vec![
            raw(207, &principal),
            raw(207, &home),
            raw(207, &calendars),
            raw(207, &report),
            raw(
                207,
                &multistat(&props(
                    "/cal/home/",
                    "<C:calendar-timezone-id>America/New_York</C:calendar-timezone-id>",
                )),
            ),
        ],
    );
    let c = s.provider.calendars().unwrap();
    assert_eq!(c.len(), 1);
    assert!(c[0].writable);
    assert_eq!(c[0].audience, Audience::Unknown);
    let events = s.provider.events(&c[0].id, &window()).unwrap();
    let e = &events[0];
    assert!(e.declined);
    assert!(e.id.contains("2027-03-15"));
    assert_eq!(e.span, mirror().span);
    assert_eq!(e.title, "Flora, design");
    let req = s.done();
    assert_eq!(req[3].method, "REPORT");
    assert!(req[3].body.contains("<C:expand"));
}

#[test]
fn caldav_rejects_unexpanded_recurrence_instead_of_removing_unseen_instances() {
    let data = ics(&vevent(
        "UID:x\r\nDTSTART:20270316T130000Z\r\nDTEND:20270316T140000Z\r\nRRULE:FREQ=WEEKLY",
    ));
    let report = multistat(&props(
        "/cal/e.ics",
        &format!(
            "<D:getetag>\"e\"</D:getetag><C:calendar-data><![CDATA[{data}]]></C:calendar-data>"
        ),
    ));
    let s = Mock::new(
        ProviderKind::Icloud,
        vec![raw(207, &report), raw(207, &multistat(&props("/cal/", "")))],
    );
    let cal = format!("{}cal/", s.root);
    assert!(s.provider.events(&cal, &window()).is_err());
    s.done();
}

#[test]
fn caldav_conditional_create_redact_and_delete() {
    let body = dav_owned();
    let s = Mock::new(
        ProviderKind::Icloud,
        vec![
            raw(404, ""),
            Response(
                201,
                String::new(),
                vec![("ETag".into(), "\"created\"".into())],
            ),
            version(&body, "\"current\""),
            version("", "\"updated\""),
            raw(404, ""),
            version(&body, "\"created\""),
            raw(204, ""),
        ],
    );
    let cal = format!("{}cal/", s.root);
    let receipt = s.provider.put(&cal, &mirror(), None).unwrap();
    assert_eq!(
        s.provider
            .redact(&cal, KEY, &receipt)
            .unwrap()
            .unwrap()
            .etag,
        "\"updated\""
    );
    assert!(s.provider.redact(&cal, KEY, &receipt).unwrap().is_none());
    s.provider.remove(&cal, KEY, &receipt).unwrap();
    let req = s.done();
    assert_eq!(req[1].header("If-None-Match"), Some("*"));
    assert!(req[1].body.contains("TRANSP:OPAQUE"));
    assert_eq!(req[3].header("If-Match"), Some("\"current\""));
    assert!(req[3].body.contains("X-LOCAL-COLOR:blue"));
    assert!(req[3].body.contains("SUMMARY:Busy"));
    assert!(!req[3].body.contains("May book over"));
    assert_eq!(req[6].header("If-Match"), Some("\"created\""));
    assert_eq!(req[6].method, "DELETE");
}

fn cloud_original(google: bool) -> Value {
    if google {
        let mut raw = gevent();
        raw.as_object_mut().unwrap().remove("extendedProperties");
        raw["organizer"] = json!({"self":true});
        raw["iCalUID"] = json!("series@example.invalid");
        raw["htmlLink"] = json!("https://calendar.google.com/calendar/event?eid=fixture");
        raw
    } else {
        let mut raw = mevent();
        raw.as_object_mut()
            .unwrap()
            .remove("singleValueExtendedProperties");
        raw["isOrganizer"] = json!(true);
        raw["type"] = json!("singleInstance");
        raw["attendees"] = json!([]);
        raw["iCalUId"] = json!("series@example.invalid");
        raw["webLink"] = json!("https://outlook.office.com/owa/?itemid=fixture");
        raw
    }
}

#[test]
fn cloud_originals_have_native_links_and_conditional_title_only_edits() {
    for kind in [ProviderKind::Google, ProviderKind::Outlook] {
        let g = kind == ProviderKind::Google;
        let raw = cloud_original(g);
        let list = if g { "items" } else { "value" };
        let field = if g { "summary" } else { "subject" };
        let revision = if g { "etag" } else { "@odata.etag" };
        let writable = if g {
            json!({"id":"cal","accessRole":"owner"})
        } else {
            json!({"id":"cal","canEdit":true})
        };
        let mut changed = raw.clone();
        changed[field] = json!("Revised original");
        changed[revision] = json!("\"b\"");
        let s = Mock::new(
            kind,
            vec![
                json(json!({list:[raw.clone()]})),
                json(writable.clone()),
                json(raw.clone()),
                json(changed),
            ],
        );
        let events = s.provider.events("cal", &window()).unwrap();
        assert!(events[0].can_rename && events[0].open_url.is_some());
        assert_eq!(
            events[0].ical_uid.as_deref(),
            Some("series@example.invalid")
        );
        let result = s
            .provider
            .edit_original("cal", &previous(), "Revised original")
            .unwrap();
        assert_eq!(result.etag, "\"b\"");
        let requests = s.done();
        assert_eq!(requests[3].header("If-Match"), Some("\"a\""));
        assert_eq!(requests[3].json(), json!({field:"Revised original"}));
        for mut unsafe_event in [
            if g { gevent() } else { mevent() },
            raw.clone(),
            raw.clone(),
            raw.clone(),
        ]
        .into_iter()
        .enumerate()
        {
            match unsafe_event.0 {
                1 => unsafe_event.1["attendees"] = json!([{"email":"friend@example.invalid"}]),
                2 => {
                    unsafe_event.1[if g {
                        "recurringEventId"
                    } else {
                        "seriesMasterId"
                    }] = json!("series")
                }
                3 => unsafe_event.1[revision] = json!("\"changed\""),
                _ => (),
            }
            let s = Mock::new(kind, vec![json(writable.clone()), json(unsafe_event.1)]);
            assert!(
                s.provider
                    .edit_original("cal", &previous(), "Revised original")
                    .is_err()
            );
            assert_eq!(s.done().len(), 2);
        }
        let s = Mock::new(
            kind,
            vec![json(
                json!({"id":"cal","accessRole":"reader","canEdit":false}),
            )],
        );
        assert!(
            s.provider
                .edit_original("cal", &previous(), "Revised original")
                .is_err()
        );
        assert_eq!(s.done().len(), 1);
    }
}

#[test]
fn mobile_digest_requires_ownership_and_exact_text_and_native_links_reject_other_sites() {
    for kind in [ProviderKind::Google, ProviderKind::Outlook] {
        let g = kind == ProviderKind::Google;
        let mut owned = if g { gevent() } else { mevent() };
        let digest = "d".repeat(64);
        let line = format!("{}{}:{digest}", crate::MOBILE_PREFIX, KEY);
        if g {
            owned["description"] = json!(line)
        } else {
            owned["body"] = json!({"contentType":"HTML","content":format!("<html><head><style>x</style></head><body><p>{line}</p></body></html>")})
        }
        let mut ordinary = cloud_original(g);
        ordinary["id"] = json!("ordinary");
        ordinary[if g { "htmlLink" } else { "webLink" }] =
            json!("https://outside.example.invalid/calendar/event?id=a");
        ordinary[if g { "description" } else { "body" }] =
            owned[if g { "description" } else { "body" }].clone();
        let mut mismatch = owned.clone();
        mismatch["id"] = json!("mismatch");
        if g {
            mismatch["description"] = json!(format!("{line} extra private content"));
        } else {
            mismatch["body"] =
                json!({"contentType":"Text","content":line.replace(KEY,"different")});
        }
        let page = if g { "items" } else { "value" };
        let s = Mock::new(kind, vec![json(json!({page:[owned,ordinary,mismatch]}))]);
        let rows = s.provider.events("folder", &window()).unwrap();
        assert_eq!(rows[0].mobile_link.as_deref(), Some(digest.as_str()));
        assert!(!rows[0].can_rename);
        assert!(rows[1].mobile_link.is_none() && rows[1].open_url.is_none() && !rows[1].can_rename);
        assert!(rows[2].mobile_link.is_none());
        s.done();
        let mut mirror = mirror();
        mirror.mobile_link = Some(digest.clone());
        let s = Mock::new(kind, vec![]);
        assert!(s.provider.put("folder", &mirror, None).is_err());
        mirror.mobile_link = Some("original event subject".into());
        assert!(s.provider.put("folder", &mirror, None).is_err());
        assert!(s.done().is_empty());
    }
}

fn dav_edit_access() -> Response {
    raw(
        207,
        &multistat(&props(
            "/cal/",
            "<D:current-user-privilege-set><D:privilege><D:write-content/></D:privilege></D:current-user-privilege-set>",
        )),
    )
}

#[test]
fn caldav_proves_original_shape_before_edit_and_preserves_reminders_and_unrelated_properties() {
    let fields = "UID:original@example.invalid\r\nDTSTART:20270316T130000Z\r\nDTEND:20270316T140000Z\r\nSUMMARY:Old event\r\nDESCRIPTION:Private source\r\nBEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT10M\r\nSUMMARY:Reminder title\r\nEND:VALARM";
    let single = ics(&vevent(fields));
    let series = ics(&vevent(&format!("{fields}\r\nRRULE:FREQ=DAILY")));
    let one = |id: &str, body: &str| {
        props(
            id,
            &format!(
                "<D:getetag>\"a\"</D:getetag><C:calendar-data><![CDATA[{body}]]></C:calendar-data>"
            ),
        )
    };
    let initial = ics(&vevent(
        &fields.replace("original@example.invalid", "series@example.invalid"),
    ));
    let report =
        multistat(&(one("/cal/ordinary.ics", &single) + &one("/cal/series.ics", &initial)));
    let raw_report =
        multistat(&(one("/cal/ordinary.ics", &single) + &one("/cal/series.ics", &series)));
    let s = Mock::new(
        ProviderKind::Icloud,
        vec![
            raw(207, &report),
            dav_edit_access(),
            raw(207, &raw_report),
            dav_edit_access(),
            version(&single, "\"a\""),
            version("", "\"b\""),
        ],
    );
    let cal = format!("{}cal/", s.root);
    let e = s.provider.events(&cal, &window()).unwrap();
    assert!(e[0].can_rename && e[0].open_url.is_none() && !e[1].can_rename);
    assert_eq!(e[0].ical_uid.as_deref(), Some("original@example.invalid"));
    let receipt = Receipt {
        id: e[0].remote_id.clone(),
        etag: "\"a\"".into(),
    };
    let result = s
        .provider
        .edit_original(&cal, &receipt, "Review, revise; submit")
        .unwrap();
    assert_eq!(result.etag, "\"b\"");
    let req = s.done();
    assert!(req[2].body.contains("calendar-multiget"));
    assert_eq!(req[5].header("If-Match"), Some("\"a\""));
    assert!(req[5].body.contains("SUMMARY:Review\\, revise\\; submit"));
    assert!(
        req[5].body.contains("SUMMARY:Reminder title")
            && req[5].body.contains("DESCRIPTION:Private source")
    );
    for body in [
        &series,
        &dav_owned(),
        &ics(&vevent(&format!(
            "{fields}\r\nATTENDEE:mailto:friend@example.invalid"
        ))),
    ] {
        let s = Mock::new(
            ProviderKind::Icloud,
            vec![dav_edit_access(), version(body, "\"a\"")],
        );
        let cal = format!("{}cal/", s.root);
        let r = Receipt {
            id: format!("{cal}single.ics"),
            etag: "\"a\"".into(),
        };
        assert!(s.provider.edit_original(&cal, &r, "Revised").is_err());
        assert_eq!(s.done().len(), 2);
    }
}

#[test]
fn caldav_mobile_note_survives_line_folding_and_privacy_redaction() {
    let mut m = mirror();
    let digest = "e".repeat(64);
    m.mobile_link = Some(digest.clone());
    let line = format!("{}{}:{digest}", crate::MOBILE_PREFIX, KEY);
    let s = Mock::new(ProviderKind::Icloud, vec![]);
    let cal = format!("{}cal/", s.root);
    assert!(s.provider.put(&cal, &m, None).is_err());
    assert!(s.done().is_empty());
    // A historical resource can still be recognized. New writes never add this note.
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{KEY}@calendar-sync.synthesiswork.org\r\nDTSTART:20260316T090000Z\r\nDTEND:20260316T100000Z\r\nSUMMARY:Focus time\r\nX-SYNTHESIS-CALENDAR-SYNC:{KEY}\r\nDESCRIPTION:{}\r\n {}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        &line[..60],
        &line[60..]
    );
    let prop = props(
        "/cal/copy.ics",
        &format!(
            "<D:getetag>\"a\"</D:getetag><C:calendar-data><![CDATA[{text}]]></C:calendar-data>"
        ),
    );
    let s = Mock::new(
        ProviderKind::Icloud,
        vec![
            raw(207, &multistat(&prop)),
            dav_edit_access(),
            version(&text, "\"a\""),
            version("", "\"b\""),
        ],
    );
    let cal = format!("{}cal/", s.root);
    let copies = s.provider.events(&cal, &window()).unwrap();
    assert_eq!(copies[0].mobile_link.as_deref(), Some(digest.as_str()));
    let r = Receipt {
        id: copies[0].remote_id.clone(),
        etag: "\"a\"".into(),
    };
    s.provider.redact(&cal, KEY, &r).unwrap();
    assert!(
        s.done()[3]
            .body
            .replace("\r\n ", "")
            .contains(&format!("DESCRIPTION:{line}"))
    );
}

#[cfg(any(
    feature = "disposable-providers",
    feature = "google-coordination-pilot"
))]
#[test]
fn isolated_calendar_modes_never_start_account_authentication() {
    let google = Account {
        id: "invented-google".into(),
        provider: ProviderKind::Google,
    };
    let outlook = Account {
        id: "invented-outlook".into(),
        provider: ProviderKind::Outlook,
    };
    let apple = Account {
        id: "invented-icloud".into(),
        provider: ProviderKind::Icloud,
    };
    fn reject_browser(_: &str) -> anyhow::Result<()> {
        panic!("Calendar sign-in reached a browser callback")
    }
    for result in [
        connect_oauth(&google, "unused", None, false, true, reject_browser),
        connect_oauth(&outlook, "unused", None, true, false, reject_browser),
        connect_icloud(&apple, "invented@example.invalid", "invented"),
        authorize_readers(&outlook, true, reject_browser),
        authorize_writes(&google, reject_browser),
        disconnect(&apple),
    ] {
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("credential changes are disabled")
        );
    }
}

#[cfg(any(
    feature = "disposable-providers",
    feature = "google-coordination-pilot"
))]
#[test]
fn isolated_calendars_contact_only_the_literal_loopback_service() {
    const CHILD: &str = "SCS_TEST_ISOLATED_CALENDAR_TRANSPORT";
    if let Ok(scenario) = std::env::var(CHILD) {
        for (kind, prefix) in [
            (ProviderKind::Google, "google"),
            (ProviderKind::Outlook, "outlook"),
            (ProviderKind::Icloud, "icloud"),
        ] {
            let account = Account {
                id: prefix.into(),
                provider: kind,
            };
            let api = Provider::open(&account);
            if scenario == "invalid-port" {
                assert!(api.is_err());
                continue;
            }
            let api = api.unwrap();
            assert_eq!(api.api.root.scheme(), "http");
            assert_eq!(api.api.root.host_str(), Some("127.0.0.1"));
            assert_eq!(api.api.root.path(), format!("/{prefix}/"));
            let local = api.api.root.join("fixture").unwrap();
            assert!(api.api.trusted(&local).is_ok());
            for blocked in [
                "https://calendar.example.invalid/events",
                "http://localhost/events",
                "http://127.0.0.1:1/events",
            ] {
                assert!(api.api.trusted(&Url::parse(blocked).unwrap()).is_err());
            }
            assert!(api.account_identity().unwrap().contains("invented"));
            if kind == ProviderKind::Icloud {
                // An authenticated CalDAV response cannot hand the fixture client another origin.
                assert!(
                    api.account_identity()
                        .unwrap_err()
                        .to_string()
                        .contains("loopback")
                );
            }
        }
        return;
    }
    let mut responses = vec![
        json(json!({"id":"invented-google"})),
        json(json!({"id":"invented-outlook"})),
    ];
    for href in ["/icloud/invented-principal/", "http://127.0.0.1:1/other/"] {
        responses.push(raw(
            207,
            &multistat(&props(
                "/icloud/",
                &format!(
                    "<D:current-user-principal><D:href>{href}</D:href></D:current-user-principal>"
                ),
            )),
        ));
    }
    let server = Mock::new(ProviderKind::Google, responses);
    let port = Url::parse(&server.root)
        .unwrap()
        .port()
        .unwrap()
        .to_string();
    for setting in [
        None,
        Some("0"),
        Some("https://example.invalid"),
        Some(&port),
    ] {
        let valid = setting == Some(&port);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "tests::isolated_calendars_contact_only_the_literal_loopback_service",
            ])
            .env(CHILD, if valid { "check" } else { "invalid-port" })
            .env_remove("SCS_DISPOSABLE_PORT")
            .env("SCS_DISPOSABLE_WORKER", "pilot-device")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("NO_PROXY", "");
        if let Some(port) = setting {
            child.env("SCS_DISPOSABLE_PORT", port);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let requests = server.done();
    assert_eq!(requests[0].path, "/google/users/me/calendarList/primary");
    assert!(requests[1].path.starts_with("/outlook/me?"));
    assert!(
        requests[2..]
            .iter()
            .all(|r| r.path == "/icloud/" && r.method == "PROPFIND")
    );
    for request in &requests {
        assert_eq!(request.header("x-fixture-device"), Some("pilot-device"));
    }
    for request in &requests[..2] {
        assert_eq!(request.header("Authorization"), Some("Bearer disposable"));
    }
    assert!(
        requests[2]
            .header("Authorization")
            .unwrap()
            .starts_with("Basic ")
    );
}

#[test]
fn paired_properties_and_stripped_identifiers_never_become_editable_sources() {
    let mut paired = gevent();
    paired["extendedProperties"] = json!({"private":{"scsOccurrenceV1":"opaque"}});
    let mut stripped = paired.clone();
    stripped["extendedProperties"] = json!({});
    stripped["id"] = json!("e".repeat(64));
    let mut agenda = paired.clone();
    agenda["id"] = json!("agenda");
    agenda["extendedProperties"] = json!({"private":{"scsAgenda":"1"}});
    let mock = Mock::new(
        ProviderKind::Google,
        vec![json(json!({"items":[paired,stripped,agenda]}))],
    );
    let rows = mock.provider.events("destination", &window()).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|e| e.mirror_key.is_some() && !e.can_rename));
    assert_eq!(rows[2].mirror_key.as_deref(), Some("agenda-output"));
    mock.done();
}

#[test]
fn independent_guard_rejects_a_late_manual_reservation_before_post() {
    let mut m = mirror();
    m.key = KEY.replacen("scs1", "scs2", 1);
    m.title = "Busy".into();
    let mut hold = gevent();
    hold["summary"] = json!("Reserved");
    hold["extendedProperties"] = json!({});
    let mock = Mock::new(ProviderKind::Google, vec![json(json!({"items":[hold]}))]);
    assert!(mock.provider.put("destination", &m, None).is_err());
    assert!(mock.done().iter().all(|r| r.method == "GET"));
}
