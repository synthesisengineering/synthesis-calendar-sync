//! Owner-only calendar index. An availability copy belongs to a visible source
//! only when both the route and its occurrence marker agree. Times and titles
//! are never identifiers.
use crate::{
    Endpoint, Route, bounds, fingerprint,
    safety::{Origin, origin},
};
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
    pub review: Option<&'static str>,
    pub declined: bool,
    pub busy: bool,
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
        let kind = origin(&self.event);
        let owned = matches!(kind, Origin::Output) || self.event.mirror_key.is_some();
        let uncertain = !matches!(kind, Origin::Original) || owned || self.event.evidence.altered;
        Item {
            id: d.id,
            endpoint: d.endpoint,
            calendar: d.calendar,
            title: if owned { "Busy".into() } else { d.title },
            start: d.start,
            end: d.end,
            all_day: d.all_day,
            copies: vec![],
            standalone_copy: owned,
            review: uncertain.then_some(if owned {
                "Unverified block"
            } else {
                "Confirm whether this is your reservation"
            }),
            declined: self.event.declined,
            busy: !self.event.free && !self.event.declined,
            editable: !uncertain && self.writable && self.event.can_rename,
            revision: self.event.etag.clone(),
            remote_id: self.event.remote_id.clone(),
            open_url: if uncertain {
                None
            } else {
                self.event.open_url.clone()
            },
        }
    }
}

/// A marker proves a relationship only on the intended destination and for
/// an intact block within this occurrence. Missing or repeated evidence never
/// removes a row from the owner's view.
fn valid_block(source: &Located, copy: &Located) -> bool {
    use calendar_sync_providers::{Span, TITLES};
    let event = &copy.event;
    let proof = &event.evidence;
    !proof.altered
        && !proof.manual
        && !proof.invitation
        && !event.free
        && !event.declined
        && event.notes.is_empty()
        && TITLES.contains(&event.title.as_str())
        && match (&source.event.span, &event.span) {
            (Span::Timed { start: a, end: b }, Span::Timed { start: x, end: y }) => {
                a <= x && x < y && y <= b
            }
            (Span::AllDay { start: a, end: b }, Span::AllDay { start: x, end: y }) => {
                a <= x && x < y && y <= b
            }
            _ => false,
        }
}

pub fn calendar(items: &[Located], routes: &[Route]) -> Vec<Item> {
    let mut output = Vec::new();
    let mut marked: BTreeMap<_, Vec<&Located>> = BTreeMap::new();
    for row in items {
        if !crate::safety::agenda_output(&row.event)
            && let Some(key) = &row.event.mirror_key
        {
            marked
                .entry((row.endpoint.label(), key.clone()))
                .or_default()
                .push(row);
        }
    }
    let mut expected: BTreeMap<_, Option<usize>> = BTreeMap::new();
    for source in items
        .iter()
        .filter(|e| e.event.mirror_key.is_none() && !crate::safety::agenda_output(&e.event))
    {
        let item = source.item();
        if item.review.is_none() && item.busy {
            for r in routes
                .iter()
                .filter(|r| r.from == source.endpoint && r.protected())
            {
                let dest = r.to.label();
                let mut consider = |key: String| {
                    let k = (dest.clone(), key);
                    if let Some(rows) = marked.get(&k)
                        && rows.len() == 1
                        && valid_block(source, rows[0])
                    {
                        expected
                            .entry(k)
                            .and_modify(|v| *v = None)
                            .or_insert(Some(output.len()));
                    }
                };
                // The bounded keyspace avoids scanning every destination
                // event for each source when several accounts are active.
                for index in 0..crate::safety::MAX_FRAGMENTS {
                    consider(r.fragment_key(&source.event.id, index));
                }
            }
        }
        output.push(item);
    }
    for (key, rows) in marked {
        if let Some(Some(i)) = expected.get(&key) {
            output[*i].copies.push(rows[0].detail());
        } else {
            output.extend(rows.into_iter().map(Located::item));
        }
    }
    for item in &mut output {
        item.copies
            .sort_by(|a, b| (&a.calendar, &a.start, &a.id).cmp(&(&b.calendar, &b.start, &b.id)));
    }
    output.sort_by(|a, b| {
        (&a.start, &a.end, &a.calendar, &a.id).cmp(&(&b.start, &b.end, &b.calendar, &b.id))
    });
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Policy, sample};
    use calendar_sync_providers::Span;
    fn located(ep: &Endpoint, event: Event) -> Located {
        Located {
            endpoint: ep.clone(),
            name: ep.label(),
            writable: true,
            event,
        }
    }
    fn example() -> (Route, Event, Event) {
        let route = Route::new(
            Endpoint::parse("one/inbox").unwrap(),
            Endpoint::parse("two/inbox").unwrap(),
            Policy::default(),
        )
        .unwrap();
        let event = sample::source_events("normal").remove(0).1;
        let mut copy = event.clone();
        copy.id = "occupied".into();
        copy.title = "Busy".into();
        copy.evidence = Default::default();
        copy.mirror_key = Some(route.fragment_key(&event.id, 1));
        copy.notes.clear();
        copy.can_rename = false;
        if let Span::Timed { start, .. } = &mut copy.span {
            *start += chrono::Duration::minutes(10);
        }
        (route, event, copy)
    }

    #[test]
    fn split_occurrence_uses_only_an_intact_unique_destination_marker() {
        let (route, event, block) = example();
        let rows = |copies: Vec<Event>| {
            let mut xs = vec![located(&route.from, event.clone())];
            xs.extend(copies.into_iter().map(|c| located(&route.to, c)));
            calendar(&xs, std::slice::from_ref(&route))
        };
        assert_eq!(rows(vec![block.clone()])[0].copies.len(), 1);
        let mut second = block.clone();
        second.id = "duplicate".into();
        let duplicate = rows(vec![block.clone(), second]);
        assert_eq!(duplicate.len(), 3);
        assert!(duplicate.iter().all(|r| r.copies.is_empty()));
        for damage in ["notes", "invite", "altered", "title", "marker", "shift"] {
            let mut b = block.clone();
            match damage {
                "notes" => b.notes = "added by owner".into(),
                "invite" => b.evidence.invitation = true,
                "altered" => b.evidence.altered = true,
                "title" => b.title = "Owner edit".into(),
                "marker" => b.mirror_key = Some("other".into()),
                _ => {
                    if let Span::Timed { end, .. } = &mut b.span {
                        *end += chrono::Duration::hours(1);
                    }
                }
            }
            let uncertain = rows(vec![b]);
            assert_eq!(uncertain.len(), 2);
            assert!(uncertain.iter().any(|r| r.standalone_copy
                && r.title == "Busy"
                && r.review.is_some()
                && !r.editable));
        }
    }

    #[test]
    fn unmarked_hold_stays_visible_output_is_never_an_input() {
        let (route, mut event, _) = example();
        event.title = "Hold".into();
        event.notes.clear();
        event.evidence = Default::default();
        let mut exported = event.clone();
        exported.ical_uid = Some("scs-agenda-example@agenda.invalid".into());
        let uncertain = calendar(
            &[
                located(&route.from, event.clone()),
                located(&route.from, exported),
            ],
            &[],
        );
        assert_eq!(uncertain.len(), 1);
        assert!(uncertain[0].review.is_some());
        assert!(!uncertain[0].editable);
        event.evidence.manual = true;
        let human = calendar(&[located(&route.from, event)], &[]);
        assert!(!human[0].standalone_copy && human[0].review.is_none());
    }
}
