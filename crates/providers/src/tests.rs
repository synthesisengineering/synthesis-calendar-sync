use super::*;
use crate::http::{Api, Auth};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use url::Url;

const KEY: &str = "scs1-0123456789abcdef01234567-0123456789abcdef0123456789abcdef";
const PROP: &str = "String {968abf35-1da6-47b7-b85a-d1d680e78564} Name SynthesisCalendarSyncKey";

pub(super) struct Response(u16, String, Vec<(String, String)>);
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
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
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
    provider: Provider,
    pub root: String,
    worker: JoinHandle<Vec<Request>>,
}

impl Mock {
    pub fn new(kind: ProviderKind, responses: Vec<Response>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let root = format!("http://{}/", listener.local_addr().unwrap());
        let address = root.trim_end_matches('/').to_owned();
        let worker = thread::spawn(move || {
            let mut seen = Vec::new();
            for Response(status, body, headers) in responses {
                let until = Instant::now() + Duration::from_secs(4);
                let mut client = loop {
                    if let Ok((stream, _)) = listener.accept() {
                        break stream;
                    }
                    if Instant::now() > until {
                        panic!("Expected another HTTP request, observed {seen:?}");
                    }
                    thread::sleep(Duration::from_millis(5));
                };
                client.set_nonblocking(false).unwrap();
                seen.push(read_request(&client));
                let body = body.replace("$ORIGIN", &address);
                write!(
                    client,
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n",
                    body.len()
                )
                .unwrap();
                for (name, value) in headers {
                    write!(client, "{name}: {value}\r\n").unwrap();
                }
                write!(client, "\r\n{body}").unwrap();
                client.shutdown(std::net::Shutdown::Write).unwrap();
                let _ = std::io::copy(&mut client, &mut std::io::sink());
            }
            seen
        });
        let auth = if kind == ProviderKind::Icloud {
            Auth::Basic("reader@example.invalid".into(), "fixture".into())
        } else {
            Auth::Bearer("test-token".into())
        };
        let api = Api {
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
            worker,
        }
    }
    pub fn done(self) -> Vec<Request> {
        self.worker.join().unwrap()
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
        key: KEY.into(),
        title: "Focus time — may book over".into(),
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
    json!({"id":"target-id","etag":"\"a\"","summary":"Focus time — may book over",
    "start":{"dateTime":"2027-03-16T13:00:00Z"},"end":{"dateTime":"2027-03-16T14:00:00Z"},
    "extendedProperties":{"private":{"scsMirrorKey":KEY}}})
}
fn mevent() -> Value {
    json!({"id":"target-id","@odata.etag":"\"a\"","subject":"Focus time — may book over",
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
        "UID:owned\r\nDTSTART:20270316T130000Z\r\nDTEND:20270316T140000Z\r\nSUMMARY:Focus time — may book over\r\nX-SYNTHESIS-CALENDAR-SYNC:{KEY}\r\nX-LOCAL-COLOR:blue"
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
    assert!(!req[3].body.contains("may book over"));
    assert_eq!(req[6].header("If-Match"), Some("\"created\""));
    assert_eq!(req[6].method, "DELETE");
}
