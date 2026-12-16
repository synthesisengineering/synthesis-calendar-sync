use super::{Documents, MAX_READ_AGE, WriteOutcome, body, check, valid_id};
use anyhow::{Context, Result, bail, ensure};
use chrono::DateTime;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use std::time::Instant;

const MAX_TEXT: usize = 900_000;

/// A snapshot of the paired document. Indices in Docs API operations count UTF-16 code units.
pub struct Document {
    pub text: String,
    pub revision: String,
    pub server_time: i64,
    id: String,
    tab: String,
    end: u64,
    started: Instant,
}

impl Documents {
    pub fn read(&self, id: &str) -> Result<Document> {
        ensure!(valid_id(id), "Invalid coordination document ID");
        let started = Instant::now();
        let reply = check(self.send(self.get(self.transport.docs.join(id)?).query(&[
            ("includeTabsContent", "true"),
            ("suggestionsViewMode", "SUGGESTIONS_INLINE"),
        ]))?)?;
        let server_time = google_time(reply.headers())?;
        let doc = parse(id, body(reply)?, server_time, started)?;
        ensure!(
            started.elapsed() <= MAX_READ_AGE,
            "Google's coordination time sample expired. Read the document again."
        );
        Ok(doc)
    }

    pub fn replace(&self, id: &str, old: &Document, text: &str) -> Result<WriteOutcome> {
        ensure!(
            valid_id(id) && old.id == id,
            "The observed revision belongs to a different coordination document"
        );
        ensure!(
            valid_revision(&old.revision) && valid_text(text),
            "Invalid coordination revision or envelope"
        );
        if old.started.elapsed() > MAX_READ_AGE {
            return Ok(WriteOutcome::Stale);
        }
        let mut requests = Vec::new();
        if old.end > 1 {
            requests.push(json!({"deleteContentRange":{"range":{"startIndex":1, "endIndex":old.end, "tabId":old.tab}}}));
        }
        if !text.is_empty() {
            requests
                .push(json!({"insertText":{"location":{"index":1, "tabId":old.tab}, "text":text}}));
        }
        if requests.is_empty() {
            return Ok(if self.read(id)?.revision == old.revision {
                WriteOutcome::Applied
            } else {
                WriteOutcome::Stale
            });
        }
        let batch = self
            .transport
            .client
            .post(self.transport.docs.join(&format!("./{id}:batchUpdate"))?)
            .bearer_auth(&self.access)
            .json(
                &json!({"writeControl":{"requiredRevisionId":old.revision}, "requests":requests}),
            );
        self.consume_home_check(id)?;
        if old.started.elapsed() > MAX_READ_AGE {
            return Ok(WriteOutcome::Stale);
        }
        let Ok(reply) = self.send(batch) else {
            return Ok(WriteOutcome::Unknown);
        };
        match reply.status() {
            StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED => Ok(WriteOutcome::Stale),
            StatusCode::BAD_REQUEST => {
                // Google guarantees HTTP 400 for a stale required revision, without a specific
                // error reason or message. Distinguish a conflict from invalid content by readback.
                drop(reply);
                if self.read(id)?.revision != old.revision {
                    Ok(WriteOutcome::Stale)
                } else {
                    bail!(
                        "Google rejected the document update at its current revision. Check the document structure before syncing."
                    )
                }
            }
            status if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
                Ok(WriteOutcome::Unknown)
            }
            _ => {
                let reply = check(reply)?;
                let Ok(applied) = body(reply) else {
                    return Ok(WriteOutcome::Unknown);
                };
                let verified = applied["documentId"].as_str() == Some(id)
                    && applied["replies"]
                        .as_array()
                        .is_some_and(|r| r.len() == requests.len())
                    && applied
                        .pointer("/writeControl/requiredRevisionId")
                        .and_then(Value::as_str)
                        .is_some_and(valid_revision);
                Ok(if verified {
                    WriteOutcome::Applied
                } else {
                    WriteOutcome::Unknown
                })
            }
        }
    }
}

fn google_time(headers: &header::HeaderMap) -> Result<i64> {
    ensure!(
        headers
            .get_all(header::AGE)
            .iter()
            .all(|age| age.as_bytes() == b"0"),
        "Google returned a cached coordination time"
    );
    let mut dates = headers.get_all(header::DATE).iter();
    let date = dates
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.ends_with(" GMT"))
        .context("Google did not return a usable server time")?;
    ensure!(
        dates.next().is_none(),
        "Google returned conflicting coordination times"
    );
    Ok(DateTime::parse_from_rfc2822(date)
        .context("Google returned an invalid server time")?
        .timestamp())
}

fn valid_revision(s: &str) -> bool {
    !s.is_empty() && s.len() <= 2048 && s.bytes().all(|c| c.is_ascii_graphic())
}

fn valid_text(s: &str) -> bool {
    s.len() <= MAX_TEXT
        && s.chars().all(|c| {
            !c.is_control() && !matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{2028}' | '\u{2029}')
        })
}

fn blank(v: &Value) -> bool {
    v.is_null()
        || v.as_array().is_some_and(Vec::is_empty)
        || v.as_object().is_some_and(|o| o.is_empty())
}

fn parse(id: &str, doc: Value, server_time: i64, started: Instant) -> Result<Document> {
    ensure!(
        doc["documentId"].as_str() == Some(id),
        "Google returned another coordination document"
    );
    let revision = doc["revisionId"]
        .as_str()
        .filter(|s| valid_revision(s))
        .context("Google did not return an editable document revision")?
        .to_owned();
    let [tab] = doc["tabs"]
        .as_array()
        .context("Google did not return document tabs")?
        .as_slice()
    else {
        bail!("The coordination file must contain one document tab")
    };
    ensure!(
        blank(&tab["childTabs"]) && blank(&doc["body"]),
        "The coordination file has unexpected document content"
    );
    let tab_id = tab
        .pointer("/tabProperties/tabId")
        .and_then(Value::as_str)
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 256
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
        })
        .context("Google returned an invalid coordination tab")?;
    let state = &tab["documentTab"];
    for key in [
        "headers",
        "footers",
        "footnotes",
        "inlineObjects",
        "positionedObjects",
        "namedRanges",
        "lists",
    ] {
        ensure!(
            blank(&state[key]),
            "The coordination file contains additional document content"
        );
    }
    let blocks = state
        .pointer("/body/content")
        .and_then(Value::as_array)
        .context("Google did not return the document body")?;
    // Docs can include the implicit section boundary before the first editable character.
    let paragraph = match blocks.as_slice() {
        [p] => p,
        [section, p]
            if section["sectionBreak"].is_object()
                && section["endIndex"] == 1
                && section.get("startIndex").is_none_or(|x| x == 0) =>
        {
            p
        }
        _ => bail!("The coordination file must contain one plain paragraph"),
    };
    ensure!(
        paragraph["startIndex"] == 1 && paragraph["paragraph"].is_object(),
        "Unexpected coordination document structure"
    );
    let elements = paragraph
        .pointer("/paragraph/elements")
        .and_then(Value::as_array)
        .context("Google returned an invalid paragraph")?;
    let mut full = String::new();
    let mut index = 1_u64;
    for element in elements {
        let fields = element.as_object().context("Invalid document element")?;
        ensure!(
            fields
                .keys()
                .all(|k| matches!(k.as_str(), "startIndex" | "endIndex" | "textRun")),
            "The coordination document contains non-text content or pending suggestions"
        );
        let run = element["textRun"]
            .as_object()
            .context("The coordination document contains non-text content")?;
        ensure!(
            run.keys()
                .all(|k| matches!(k.as_str(), "content" | "textStyle"))
                && element.pointer("/textRun/textStyle/link").is_none(),
            "Unexpected formatting or suggestions in coordination text"
        );
        let content = run
            .get("content")
            .and_then(Value::as_str)
            .context("Missing coordination text")?;
        ensure!(
            element["startIndex"].as_u64() == Some(index),
            "Invalid coordination text offsets"
        );
        index += content.encode_utf16().count() as u64;
        ensure!(
            element["endIndex"].as_u64() == Some(index)
                && full.len() + content.len() <= MAX_TEXT + 1,
            "Invalid coordination text length"
        );
        full.push_str(content);
    }
    ensure!(
        paragraph["endIndex"].as_u64() == Some(index)
            && full.pop() == Some('\n')
            && valid_text(&full),
        "The coordination file must contain one unmodified line of encrypted state"
    );
    Ok(Document {
        text: full,
        revision,
        server_time,
        id: id.into(),
        tab: tab_id.into(),
        end: index - 1,
        started,
    })
}
