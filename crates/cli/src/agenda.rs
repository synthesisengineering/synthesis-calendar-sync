use crate::store::Store;
use anyhow::{Context, Result, ensure};
use calendar_sync_core::{
    Endpoint, Policy, Route,
    agenda::{self, Located},
    sample,
};
use calendar_sync_providers::{Provider, Span, Window};
use chrono::{Days, Local, NaiveDate, TimeZone, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn date_window(date: NaiveDate, days: u64) -> Result<Window> {
    date_window_in(date, days, &Local)
}

pub(crate) fn date_window_in<T: TimeZone>(date: NaiveDate, days: u64, zone: &T) -> Result<Window> {
    let until = date
        .checked_add_days(Days::new(days))
        .context("End date is out of range")?;
    let first = |d: NaiveDate| {
        (0..24)
            .find_map(|h| {
                zone.from_local_datetime(&d.and_hms_opt(h, 0, 0)?)
                    .earliest()
            })
            .map(|d| d.with_timezone(&Utc))
            .context("Date does not exist in your time zone")
    };
    Ok(Window {
        start: first(date)?,
        end: first(until)?,
    })
}
fn in_range(span: &Span, date: NaiveDate, days: u64, w: &Window) -> bool {
    match span {
        Span::Timed { start, end } => *start < w.end && *end > w.start,
        Span::AllDay { start, end } => *start < date + Days::new(days) && *end > date,
    }
}
pub fn read(store: &Store, date: NaiveDate, days: u64) -> Result<Value> {
    let w = date_window(date, days)?;
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    for account in store.accounts()? {
        let api = match Provider::open(&store.vault(&account)?) {
            Ok(v) => v,
            Err(e) => {
                errors.push(json!({"account":account.id,"error":e.to_string()}));
                continue;
            }
        };
        let calendars = match api.calendars() {
            Ok(v) => v,
            Err(e) => {
                errors.push(json!({"account":account.id,"error":e.to_string()}));
                continue;
            }
        };
        for cal in calendars {
            let ep = Endpoint {
                account: account.id.clone(),
                calendar: cal.id.clone(),
            };
            let events = match api.events(&cal.id, &w) {
                Ok(v) => v,
                Err(e) => {
                    errors.push(json!({"calendar":ep.label(),"error":e.to_string()}));
                    continue;
                }
            };
            for event in events
                .into_iter()
                .filter(|e| in_range(&e.span, date, days, &w))
            {
                entries.push(Located {
                    endpoint: ep.clone(),
                    name: format!("{} / {}", account.id, cal.name),
                    writable: cal.writable,
                    event,
                });
            }
        }
    }
    let mut items = crate::migration::group(store, agenda::calendar(&entries, &store.routes()?))?;
    if crate::migration::observing(store)? {
        for item in &mut items {
            item.editable = false;
            item.open_url = None;
        }
    } else if crate::coordination::attached(store)? {
        for item in &mut items {
            item.editable = false;
        }
    }
    Ok(
        json!({"days":days,"from":date,"timezone":"local","invented":false,"items":items,"errors":errors}),
    )
}
pub fn invented(date: NaiveDate, days: u64) -> Result<Value> {
    let originals = sample::source_events("normal");
    let demo = sample::demo("normal", false)?;
    let mut entries = Vec::new();
    let mut routes = BTreeMap::new();
    for (name, event, _) in &originals {
        let ep = Endpoint::parse(name)?;
        entries.push(Located {
            endpoint: ep.clone(),
            name: name.to_string(),
            writable: false,
            event: event.clone(),
        });
        for row in demo["rows"].as_array().context("Sample rows missing")? {
            if row["source"] != *name {
                continue;
            }
            let to = Endpoint::parse(
                row["destination"]
                    .as_str()
                    .context("Invalid sample destination")?,
            )?;
            let route = Route::new(ep.clone(), to.clone(), Policy::default())?;
            if row["source_ref"] != route.source_ref(&event.id) {
                continue;
            }
            let key = format!("scs1-{}-{}", route.id, route.source_ref(&event.id));
            let mut block = event.clone();
            block.id = key.clone();
            block.remote_id = key.clone();
            block.title = row["title"]
                .as_str()
                .context("Missing sample title")?
                .to_owned();
            block.notes.clear();
            block.mirror_key = Some(key);
            entries.push(Located {
                endpoint: to.clone(),
                name: to.label(),
                writable: false,
                event: block,
            });
            routes.insert(route.id.clone(), route);
        }
    }
    let day = |d| NaiveDate::from_ymd_opt(2027, 3, d).unwrap();
    let hour = |d, h| Utc.with_ymd_and_hms(2027, 3, d, h, 0, 0).unwrap();
    for (id, title, span) in [
        (
            "fair",
            "Community print fair",
            Span::AllDay {
                start: day(15),
                end: day(16),
            },
        ),
        (
            "press",
            "Press check at the studio",
            Span::Timed {
                start: hour(17, 14),
                end: hour(17, 15),
            },
        ),
        (
            "workshop",
            "Volunteer map workshop",
            Span::Timed {
                start: hour(19, 17),
                end: hour(19, 18),
            },
        ),
    ] {
        let mut event = originals[0].1.clone();
        event.id = id.into();
        event.remote_id = id.into();
        event.title = title.into();
        event.notes.clear();
        event.span = span;
        entries.push(Located {
            endpoint: Endpoint::parse("icloud/home")?,
            name: "icloud/home".into(),
            writable: false,
            event,
        });
    }
    let w = date_window(date, days)?;
    entries.retain(|e| in_range(&e.event.span, date, days, &w));
    Ok(
        json!({"from":date,"days":days,"timezone":"local","invented":true,"items":agenda::calendar(&entries,&routes.into_values().collect::<Vec<_>>()),"errors":[]}),
    )
}
pub fn edit_title(
    store: &Store,
    endpoint: &str,
    id: &str,
    revision: &str,
    confirm: bool,
) -> Result<Value> {
    use std::io::Read;
    ensure!(confirm, "Confirm the original event title change");
    let mut value = String::new();
    std::io::stdin().take(8193).read_to_string(&mut value)?;
    let title = value.trim();
    ensure!(
        !title.is_empty() && title.chars().count() <= 512 && !title.chars().any(char::is_control),
        "Use a single-line event title up to 512 characters"
    );
    let ep = Endpoint::parse(endpoint)?;
    let _lock = store.lock()?;
    crate::require_original_edit(store)?;
    ensure!(
        !crate::migration::is_linked_destination(store, &ep, id)?,
        "This event is a confirmed availability copy. Open its original to edit."
    );
    let api = Provider::open(&store.provider_account(&ep.account)?)?;
    let receipt = api.edit_original(
        &ep.calendar,
        &calendar_sync_providers::Receipt {
            id: id.into(),
            etag: revision.into(),
        },
        title,
    )?;
    Ok(json!({"edited":true,"revision":receipt.etag}))
}
