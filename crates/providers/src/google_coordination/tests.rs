use super::*;
use crate::{
    ProviderKind,
    tests::{Mock, Response},
};
use serde_json::{Value, json};

const ID: &str = "example-document-1";
const SETUP: &str = "b897f216c498436180dcad12e8cfdde4";
const REV: &str = "example-revision-1";
const DATE: &str = "Thu, 10 Dec 2026 15:00:00 GMT";

pub(super) fn transport(mock: &Mock) -> Transport {
    let root = Url::parse(&mock.root).unwrap();
    Transport {
        client: Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap(),
        docs: root.join("v1/documents/").unwrap(),
        drive: root.join("drive/v3/").unwrap(),
    }
}
fn docs(mock: &Mock) -> Documents {
    Documents::new(transport(mock), "invented-access".into())
}
fn answer(status: u16, v: Value) -> Response {
    Response(status, v.to_string(), vec![])
}
fn timed(v: Value) -> Response {
    Response(200, v.to_string(), vec![("Date".into(), DATE.into())])
}
fn file(id: &str, setup: &str) -> Value {
    json!({"id":id,"appProperties":{"scsCoordinator":"v1","scsSetup":setup}})
}
fn doc(text: &str) -> Value {
    let n = 2 + text.encode_utf16().count();
    json!({"documentId":ID,"revisionId":REV,"title":"A new name chosen by its owner","tabs":[{
        "tabProperties":{"tabId":"t.0"},"documentTab":{"body":{"content":[
            {"endIndex":1,"sectionBreak":{}},
            {"startIndex":1,"endIndex":n,"paragraph":{"elements":[
                {"startIndex":1,"endIndex":n,"textRun":{"content":format!("{text}\n"),"textStyle":{}}}
            ]}}
        ]}}
    }]})
}
#[test]
fn normal_native_document_creation_pins_the_owner_marker_tab_clock_and_version() -> Result<()> {
    let mock = Mock::new(
        ProviderKind::Google,
        vec![
            answer(200, json!({"user":{"permissionId":"invented-owner"}})),
            answer(200, json!({"files":[]})),
            answer(200, json!({"id":ID})),
            answer(200, json!({"files":[file(ID,SETUP)]})),
            timed(doc("🪴a")),
            answer(
                200,
                json!({"documentId":ID,"replies":[{},{}],"writeControl":{"requiredRevisionId":"another-revision"}}),
            ),
        ],
    );
    let api = docs(&mock);
    assert_eq!(api.owner()?, "invented-owner");
    let id = api.create(SETUP)?;
    assert_eq!(id, ID);
    api.verify_home(&id)?;
    let old = api.read(&id)?;
    assert_eq!(old.text, "🪴a");
    assert_eq!(
        old.server_time,
        chrono::DateTime::parse_from_rfc2822(DATE)?.timestamp()
    );
    assert_eq!(api.replace(&id, &old, "next")?, WriteOutcome::Applied);
    let requests = mock.done();
    for request in &requests {
        assert_eq!(
            request.header("Authorization"),
            Some("Bearer invented-access")
        );
    }
    let params = |path: &str| {
        let url = Url::parse("http://127.0.0.1").unwrap().join(path).unwrap();
        url.query_pairs()
            .into_owned()
            .collect::<std::collections::HashMap<String, String>>()
    };
    assert_eq!(params(&requests[0].path)["fields"], "user(permissionId)");
    assert_eq!(params(&requests[1].path)["q"], LIST_QUERY);
    assert_eq!(params(&requests[1].path)["pageSize"], "2");
    assert_eq!(requests[2].method, "POST");
    assert!(requests[2].path.starts_with("/drive/v3/files?"));
    assert_eq!(
        requests[2].json(),
        json!({"name":TITLE,"mimeType":DOC_TYPE,"appProperties":{"scsCoordinator":"v1","scsSetup":SETUP}})
    );
    assert!(
        requests[4]
            .path
            .starts_with(&format!("/v1/documents/{ID}?"))
    );
    assert_eq!(params(&requests[4].path)["includeTabsContent"], "true");
    assert!(
        requests[4]
            .header("Cache-Control")
            .unwrap()
            .contains("no-store")
    );
    assert_eq!(requests[5].path, format!("/v1/documents/{ID}:batchUpdate"));
    assert_eq!(
        requests[5].json(),
        json!({"writeControl":{"requiredRevisionId":REV},"requests":[
            {"deleteContentRange":{"range":{"startIndex":1,"endIndex":4,"tabId":"t.0"}}},
            {"insertText":{"location":{"index":1,"tabId":"t.0"},"text":"next"}}
        ]})
    );
    Ok(())
}

#[test]
fn discovery_never_creates_or_chooses_ambiguous_foreign_or_paged_roots() -> Result<()> {
    let same = file(ID, SETUP);
    let other = file("second", "different-setup-identity");
    let mock = Mock::new(
        ProviderKind::Google,
        vec![
            answer(200, json!({"files":[same]})),
            answer(200, json!({"files":[same]})),
            answer(200, json!({"files":[]})),
            answer(200, json!({"files":[other]})),
            answer(200, json!({"files":[same,other]})),
            answer(200, json!({"files":[],"nextPageToken":"continued"})),
            answer(200, json!({"files":[same],"incompleteSearch":true})),
            answer(
                200,
                json!({"files":[{"id":ID,"appProperties":{"scsSetup":SETUP}}]}),
            ),
            answer(200, json!({"files":[other]})),
        ],
    );
    let api = docs(&mock);
    assert_eq!(api.create(SETUP)?, ID);
    assert_eq!(api.recover_create(SETUP)?, ID);
    assert!(api.recover_create(SETUP).is_err());
    assert!(
        api.create(SETUP)
            .unwrap_err()
            .to_string()
            .contains("pairing code")
    );
    for _ in 0..5 {
        assert!(api.verify_home(ID).is_err());
    }
    assert!(api.read("../unexpected").is_err());
    assert!(mock.done().iter().all(|r| r.method == "GET"));
    Ok(())
}

#[test]
fn refuses_an_untrusted_document_or_clock_and_never_issues_its_update() {
    let mut other = doc("one");
    other["documentId"] = json!("another-id");
    let mut tabs = doc("one");
    let duplicate = tabs["tabs"][0].clone();
    tabs["tabs"].as_array_mut().unwrap().push(duplicate);
    let mut child = doc("one");
    child["tabs"][0]["childTabs"] = json!([{}]);
    let mut mixed = doc("one");
    mixed["tabs"][0]["documentTab"]["body"]["content"][1]["paragraph"]["elements"][0]["person"] =
        json!({});
    let mut invalid = doc("one");
    invalid["tabs"][0]["documentTab"]["body"]["content"][1]["endIndex"] = json!(999);
    let mut responses = vec![
        timed(other),
        timed(tabs),
        timed(child),
        timed(mixed),
        timed(invalid),
        timed(doc("line\nbreak")),
        answer(200, doc("one")),
    ];
    responses.push(Response(
        200,
        doc("cached").to_string(),
        vec![("Date".into(), DATE.into()), ("Age".into(), "1".into())],
    ));
    responses.push(Response(
        200,
        doc("dated").to_string(),
        vec![("Date".into(), DATE.into()), ("Date".into(), DATE.into())],
    ));
    let count = responses.len();
    let mock = Mock::new(ProviderKind::Google, responses);
    let api = docs(&mock);
    for _ in 0..count {
        assert!(api.read(ID).is_err());
    }
    mock.done();
}

#[test]
fn required_revision_rejections_lost_replies_and_quota_have_distinct_outcomes() -> Result<()> {
    let updates = [
        answer(
            400,
            json!({"error":{"status":"INVALID_ARGUMENT","message":"Invalid request"}}),
        ),
        answer(409, json!({})),
        answer(
            400,
            json!({"error":{"status":"INVALID_ARGUMENT","message":"Invalid content index"}}),
        ),
        answer(503, json!({})),
        Response(0, String::new(), vec![]),
        answer(200, json!({"documentId":"swapped","replies":[{}]})),
        Response(429, "{}".into(), vec![("Retry-After".into(), "17".into())]),
        answer(403, json!({})),
    ];
    let mut responses = vec![timed(doc(""))];
    for (i, update) in updates.into_iter().enumerate() {
        let code = update.0;
        responses.push(answer(200, json!({"files":[file(ID,SETUP)]})));
        responses.push(update);
        if code == 400 {
            let mut current = doc("");
            if i == 0 {
                current["revisionId"] = json!("another-revision");
            }
            responses.push(timed(current));
        }
    }
    let mock = Mock::new(ProviderKind::Google, responses);
    let api = docs(&mock);
    let before = api.read(ID)?;
    assert!(api.replace("another", &before, "x").is_err());
    assert!(api.replace(ID, &before, "a\nb").is_err());
    assert!(api.replace(ID, &before, &"x".repeat(900_001)).is_err());
    for _ in 0..2 {
        assert_eq!(api.replace(ID, &before, "x")?, WriteOutcome::Stale);
    }
    assert!(api.replace(ID, &before, "x").is_err());
    for _ in 0..3 {
        assert_eq!(api.replace(ID, &before, "x")?, WriteOutcome::Unknown);
    }
    assert!(
        api.replace(ID, &before, "x")
            .unwrap_err()
            .to_string()
            .contains("17 seconds")
    );
    assert!(
        api.replace(ID, &before, "x")
            .unwrap_err()
            .to_string()
            .contains("access")
    );
    let sent = mock.done();
    assert_eq!(sent.iter().filter(|r| r.method == "POST").count(), 8);
    assert_eq!(sent[2].json()["requests"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn lost_create_response_has_only_one_native_post_and_recovery_only_discovers() -> Result<()> {
    let mock = Mock::new(
        ProviderKind::Google,
        vec![
            answer(200, json!({"files":[]})),
            Response(0, String::new(), vec![]),
            answer(200, json!({"files":[]})),
            answer(200, json!({"files":[file(ID,SETUP)]})),
        ],
    );
    let api = docs(&mock);
    assert!(
        api.create(SETUP)
            .unwrap_err()
            .to_string()
            .contains("Resume this same setup")
    );
    assert!(api.recover_create(SETUP).is_err());
    assert_eq!(api.recover_create(SETUP)?, ID);
    let sent = mock.done();
    assert_eq!(sent.iter().filter(|r| r.method == "POST").count(), 1);
    Ok(())
}

#[test]
fn durable_create_callback_distinguishes_discovery_errors_from_a_definite_post_refusal()
-> Result<()> {
    let empty = || answer(200, json!({"files":[]}));
    let mock = Mock::new(
        ProviderKind::Google,
        vec![
            answer(503, json!({})),
            empty(),
            empty(),
            answer(403, json!({})),
            empty(),
            Response(0, String::new(), vec![]),
            answer(200, json!({"files":[file(ID,SETUP)]})),
        ],
    );
    let api = docs(&mock);
    let mut callbacks = 0;
    let err = api
        .create_with_intent(SETUP, || panic!("must discover first"))
        .unwrap_err();
    assert!(!definite_create_rejection(&err));
    let err = api
        .create_with_intent(SETUP, || anyhow::bail!("local write unavailable"))
        .unwrap_err();
    assert!(!definite_create_rejection(&err));
    let err = api
        .create_with_intent(SETUP, || {
            callbacks += 1;
            Ok(())
        })
        .unwrap_err();
    assert!(definite_create_rejection(&err));
    let err = api
        .create_with_intent(SETUP, || {
            callbacks += 1;
            Ok(())
        })
        .unwrap_err();
    assert!(!definite_create_rejection(&err));
    assert_eq!(
        api.create_with_intent(SETUP, || panic!("already created"))?,
        ID
    );
    assert_eq!(callbacks, 2);
    assert_eq!(mock.done().iter().filter(|r| r.method == "POST").count(), 2);
    Ok(())
}

#[test]
fn update_requires_the_sole_app_owned_file_even_with_an_editable_google_revision() -> Result<()> {
    let mock = Mock::new(
        ProviderKind::Google,
        vec![
            timed(doc("looks-valid")),
            answer(200, json!({"files":[file("different-document",SETUP)]})),
        ],
    );
    let api = docs(&mock);
    let old = api.read(ID)?;
    assert!(api.replace(ID, &old, "updated").is_err());
    assert!(mock.done().iter().all(|r| r.method == "GET"));
    Ok(())
}

#[cfg(feature = "disposable-providers")]
#[test]
fn disposable_entry_points_use_only_the_supplied_loopback_port() -> Result<()> {
    const CASE: &str = "SCS_TEST_GOOGLE_COORDINATION_ENTRY";
    if std::env::var_os(CASE).is_some() {
        sign_in(SETUP, "", None, |_| {
            panic!("fixture attempted a real browser grant")
        })?;
        assert_eq!(Documents::open(SETUP)?.owner()?, "fixture-owner");
        return Ok(());
    }
    let mock = Mock::new(
        ProviderKind::Google,
        (0..2)
            .map(|_| answer(200, json!({"user":{"permissionId":"fixture-owner"}})))
            .collect(),
    );
    let port = Url::parse(&mock.root)?.port().unwrap();
    let output=std::process::Command::new(std::env::current_exe()?).args(["--exact","google_coordination::tests::disposable_entry_points_use_only_the_supplied_loopback_port"])
        .env(CASE,"1").env("SCS_DISPOSABLE_PORT",port.to_string()).env("SCS_DISPOSABLE_WORKER","fixture-device").env("HTTP_PROXY","http://127.0.0.1:1").env("NO_PROXY","").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    for req in mock.done() {
        assert_eq!(req.header("Authorization"), Some("Bearer disposable"));
        assert_eq!(req.header("x-fixture-device"), Some("fixture-device"));
        assert!(req.path.starts_with("/drive/v3/about?"));
    }
    Ok(())
}

#[cfg(not(feature = "disposable-providers"))]
#[test]
fn live_coordination_uses_the_fixed_google_origins() -> Result<()> {
    let network = Transport::configured()?;
    assert_eq!(
        network.docs.as_str(),
        "https://docs.googleapis.com/v1/documents/"
    );
    assert_eq!(
        network.drive.as_str(),
        "https://www.googleapis.com/drive/v3/"
    );
    assert_eq!(DRIVE_FILE, "https://www.googleapis.com/auth/drive.file");
    Ok(())
}
