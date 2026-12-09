//! Owner-only calendar index. An availability copy belongs to a visible source
//! only when both the route and its occurrence marker agree. Times and titles
//! are never identifiers.
use crate::{Endpoint, Route, bounds, fingerprint};
use calendar_sync_providers::Event;
use serde::Serialize;
use std::collections::BTreeMap;

pub struct Located {
    pub endpoint: Endpoint,
    pub name: String,
    pub writable: bool,
    pub event: Event,
}
#[derive(Clone, Debug, Serialize)]
pub struct CopyView {
    pub id: String,
    pub endpoint: String,
    pub calendar: String,
    pub title: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
}
#[derive(Debug, Serialize)]
pub struct Item {
    pub id: String,
    pub endpoint: String,
    pub calendar: String,
    pub title: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub copies: Vec<CopyView>,
    pub standalone_copy: bool,
    pub editable: bool,
    pub remote_id: String,
    pub revision: Option<String>,
    pub open_url: Option<String>,
}
impl Located {
    fn detail(&self) -> CopyView {
        let (start, end, all_day) = bounds(&self.event.span);
        let endpoint = self.endpoint.label();
        CopyView {
            id: fingerprint(&[&endpoint, &self.event.id]),
            endpoint,
            calendar: self.name.clone(),
            title: if self.event.title.is_empty() {
                "Busy".into()
            } else {
                self.event.title.clone()
            },
            start,
            end,
            all_day,
        }
    }
    fn item(&self) -> Item {
        let d = self.detail();
        let owned = self.event.mirror_key.is_some();
        Item {
            id: d.id,
            endpoint: d.endpoint,
            calendar: d.calendar,
            title: d.title,
            start: d.start,
            end: d.end,
            all_day: d.all_day,
            copies: vec![],
            standalone_copy: owned,
            editable: !owned && self.writable && self.event.can_rename,
            revision: self.event.etag.clone(),
            remote_id: self.event.remote_id.clone(),
            open_url: if owned {
                None
            } else {
                self.event.open_url.clone()
            },
        }
    }
}
pub fn calendar(items: &[Located], routes: &[Route]) -> Vec<Item> {
    let mut output = Vec::new();
    let mut expected: BTreeMap<(String, String), Option<usize>> = BTreeMap::new();
    for source in items.iter().filter(|e| e.event.mirror_key.is_none()) {
        for r in routes.iter().filter(|r| r.from == source.endpoint) {
            let key = format!("scs1-{}-{}", r.id, r.source_ref(&source.event.id));
            expected
                .entry((r.to.label(), key))
                .and_modify(|v| *v = None)
                .or_insert(Some(output.len()));
        }
        output.push(source.item());
    }
    for copy in items.iter().filter(|e| e.event.mirror_key.is_some()) {
        let key = copy.event.mirror_key.as_ref().unwrap();
        if let Some(Some(i)) = expected.get(&(copy.endpoint.label(), key.clone())) {
            output[*i].copies.push(copy.detail());
        } else {
            output.push(copy.item());
        }
    }
    for item in &mut output {
        item.copies.sort_by(|a, b| {
            (&a.calendar, &a.start, &a.title).cmp(&(&b.calendar, &b.start, &b.title))
        });
    }
    output.sort_by(|a, b| {
        (&a.start, &a.end, &a.calendar, &a.id).cmp(&(&b.start, &b.end, &b.calendar, &b.id))
    });
    output
}
