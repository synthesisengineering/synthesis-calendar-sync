//! Read my Synthesis day. The owner grants a fixed field set for one use.
//! Dates can narrow the result, never widen the grant. No calendar mutation,
//! credentials, organizer addresses or provider text cross this boundary.
use crate::{agenda, store::Store};
use anyhow::{Context, Result, ensure};
use calendar_sync_core::fingerprint;
use chrono::{DateTime, Days, Local, NaiveDate, Utc};
use clap::Args;
use fs2::FileExt;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};

#[derive(Args)]
pub struct Options {
    /// Preview and allow take a JSON policy on stdin. Read never changes the grant.
    #[arg(value_parser=["preview","allow","read","refresh","revoke","status","paired-refresh","paired-withdraw"])]
    action: String,
    #[arg(long,default_value="agent",value_parser=["agent","export"])]
    audience: String,
    #[arg(long)]
    from: Option<NaiveDate>,
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..=31))]
    days: Option<u64>,
    #[arg(long)]
    times_only: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    source: String,
    calendars: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval: Option<String>,
}
const LABELS: &[&str] = &[
    "Appointment",
    "Personal appointment",
    "Focus time",
    "Reserved",
    "Meeting",
    "Project meeting",
];
fn validate(p: &Policy) -> Result<()> {
    ensure!(
        matches!(p.source.as_str(), "sample" | "paired" | "connected"),
        "Choose a calendar source."
    );
    ensure!(
        (1..=128).contains(&p.calendars.len()),
        "Choose at least one calendar. All others remain excluded."
    );
    for (key, label) in &p.calendars {
        ensure!(
            !key.is_empty() && key.len() <= 2048 && LABELS.contains(&label.as_str()),
            "Choose a calendar and a permitted generic label."
        );
    }
    Ok(())
}

fn setting(s: &Store, key: &str) -> Result<Option<Value>> {
    let text: Option<String> = s
        .db()
        .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()?;
    text.map(|t| serde_json::from_str(&t).map_err(Into::into))
        .transpose()
}
fn save(s: &Store, key: &str, v: &Value) -> Result<()> {
    s.db().execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,v.to_string()])?;
    Ok(())
}
fn random(s: &Store) -> Result<String> {
    Ok(s.db()
        .query_row("SELECT lower(hex(randomblob(32)))", [], |r| r.get(0))?)
}
fn principals(s: &Store, policy: &Policy) -> Result<BTreeMap<String, String>> {
    let mut ids = BTreeMap::new();
    if policy.source == "connected" {
        for addr in policy.calendars.keys() {
            let account = addr.split_once('/').context("Invalid calendar.")?.0;
            if !ids.contains_key(account) {
                ids.insert(account.to_owned(), s.account_proof(account)?);
            }
        }
    }
    Ok(ids)
}
fn page(s: &Store, policy: &Policy, from: NaiveDate, days: u64, native: bool) -> Result<Value> {
    let reader = match policy.source.as_str() {
        "sample" => agenda::story(from, days),
        "connected" => agenda::selected(s, from, days, Some(&policy.calendars)),
        #[cfg(target_os = "macos")]
        "paired" if native => {
            crate::paired_settings::invoke(&s.dir, "agenda", json!({"from":from,"days":days}))
        }
        _ => anyhow::bail!("This profile cannot read those calendars."),
    };
    let _ = native;
    // Provider diagnostics can contain event identifiers.
    let data = reader
        .ok()
        .context("Calendar data unavailable. No agenda was published.")?;
    ensure!(
        data["errors"].as_array().is_some_and(Vec::is_empty)
            && data["complete"] != false
            && data["stale"] != true
            && data["from"] == from.to_string()
            && data["days"] == days,
        "Incomplete calendar read. No agenda was published."
    );
    if policy.source == "paired" {
        let accounts = data["calendars"]
            .as_object()
            .context("No calendar directory.")?;
        ensure!(
            policy
                .calendars
                .keys()
                .all(|ep| ep != "icloud" && accounts.contains_key(ep)),
            "A chosen source is unavailable. Check access before publishing."
        );
    }
    Ok(data)
}
fn interval(row: &Value) -> Result<(String, String, bool)> {
    let a = row["start"].as_str().context("Missing start.")?;
    let b = row["end"].as_str().context("Missing end.")?;
    if row["all_day"] == true {
        let x = a.parse::<NaiveDate>()?;
        let y = b.parse::<NaiveDate>()?;
        ensure!(x < y, "Invalid all-day interval.");
        Ok((x.to_string(), y.to_string(), true))
    } else {
        let x = DateTime::parse_from_rfc3339(a)?.to_utc();
        let y = DateTime::parse_from_rfc3339(b)?.to_utc();
        ensure!(x < y, "Invalid interval.");
        Ok((x.to_rfc3339(), y.to_rfc3339(), false))
    }
}
fn filtered(data: &Value, policy: &Policy, key: &str, from: NaiveDate, days: u64) -> Result<Value> {
    let mut seen = BTreeSet::new();
    let mut items = vec![];
    let (mut omitted, mut unresolved) = (0, 0);
    let invented = policy.source == "sample";
    let w = agenda::date_window(from, days)?;
    for first in data["items"]
        .as_array()
        .context("Missing calendar records.")?
    {
        let all =
            std::iter::once(first).chain(first["invitations"].as_array().into_iter().flatten());
        let Some(row) = all.filter(|r| r["declined"] != true).find(|r| {
            r["endpoint"]
                .as_str()
                .is_some_and(|ep| policy.calendars.contains_key(ep))
        }) else {
            omitted += 1;
            continue;
        };
        if row["exclude_from_agenda"] == true
            || row["output"] == true
            || row["evidence"] == "agenda_output"
        {
            omitted += 1;
            continue;
        }
        if row["standalone_copy"] == true
            || (!row["review"].is_null() && row["review"] != false && row["review"] != "")
        {
            unresolved += 1;
            continue;
        }
        let ep = row["endpoint"]
            .as_str()
            .context("Missing calendar reference.")?;
        let original = row["occurrence"]
            .as_str()
            .or_else(|| row["id"].as_str())
            .filter(|id| !id.is_empty())
            .context("Missing occurrence.")?;
        let id = fingerprint(&["agenda-v1", key, ep, original]);
        ensure!(
            seen.insert(id.clone()),
            "Repeated occurrence. Review the calendar before sharing."
        );
        let (start, end, all_day) = interval(row)?;
        let overlaps = if all_day {
            start.parse::<NaiveDate>()? < from + Days::new(days) && end.parse::<NaiveDate>()? > from
        } else {
            DateTime::parse_from_rfc3339(&start)? < w.end
                && DateTime::parse_from_rfc3339(&end)? > w.start
        };
        if !overlaps {
            continue;
        }
        let mut title = policy.calendars[ep].as_str();
        // The example has an explicit owner-approved label per occurrence.
        if invented {
            title = match row["title"].as_str() {
                Some("Family appointment") => "Personal appointment",
                Some("Deep work") => "Focus time",
                Some("Hold") => "Reserved",
                Some("Project meeting") => "Project meeting",
                _ => "Appointment",
            };
        }
        items.push(json!({"id":id,"start":start,"end":end,"all_day":all_day,"title":title}));
    }
    items.sort_by(|a, b| {
        (a["start"].as_str(), a["id"].as_str()).cmp(&(b["start"].as_str(), b["id"].as_str()))
    });
    Ok(
        json!({"items":items,"from":from,"days":days,"omitted":omitted,"unresolved":unresolved,"invented":invented,"complete":unresolved==0}),
    )
}

fn calendar_file(result: &Value) -> Result<String> {
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let mut body="BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Synthesis//My Agenda//EN\r\nCALSCALE:GREGORIAN\r\n".to_string();
    for row in result["items"].as_array().context("No agenda.")? {
        let id = row["id"].as_str().context("Missing reference.")?;
        let title = row["title"].as_str().context("Missing label.")?;
        ensure!(
            id.len() == 64 && id.bytes().all(|n| n.is_ascii_hexdigit()) && LABELS.contains(&title),
            "Invalid projection."
        );
        body += &format!(
            "BEGIN:VEVENT\r\nUID:scs-agenda-{}\r\n {}@agenda.invalid\r\nDTSTAMP:{stamp}\r\nX-SYNTHESIS-AGENDA:1\r\nCLASS:PRIVATE\r\nTRANSP:TRANSPARENT\r\nSUMMARY:{title}\r\n",
            &id[..40],
            &id[40..]
        );
        let (a, b, whole) = interval(row)?;
        for (name, date) in [("DTSTART", a), ("DTEND", b)] {
            if whole {
                body += &format!(
                    "{name};VALUE=DATE:{}\r\n",
                    date.parse::<NaiveDate>()?.format("%Y%m%d")
                );
            } else {
                body += &format!(
                    "{name}:{}\r\n",
                    DateTime::parse_from_rfc3339(&date)?
                        .to_utc()
                        .format("%Y%m%dT%H%M%SZ")
                );
            }
        }
        body += "END:VEVENT\r\n";
    }
    body += "END:VCALENDAR\r\n";
    Ok(body)
}
fn create(path: &Path) -> Result<std::fs::File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.create_new(true).write(true).open(path)?)
}
fn verify_file(path: &Path, expected: Option<&str>) -> Result<()> {
    ensure!(
        !path.is_symlink() && path.try_exists()? == expected.is_some(),
        "The agenda file changed. Review it before publishing."
    );
    if let Some(hash) = expected {
        let md = path.symlink_metadata()?;
        ensure!(
            md.is_file()
                && md.len() <= 16_000_000
                && fingerprint(&[&fs::read_to_string(path)?]) == hash,
            "The exported file was modified. It was left untouched."
        );
    }
    Ok(())
}
fn publish(s: &Store, items: &Value, prior: &Value) -> Result<Value> {
    ensure!(
        items["complete"] == true,
        "Resolve uncertain entries before replacing the file."
    );
    let path = s.dir.join("my-agenda.ics");
    let expected = prior["digest"].as_str();
    verify_file(&path, expected)?;
    let projection = fingerprint(&["file-v1", &items["items"].to_string()]);
    if expected.is_some() && prior["projection"] == projection {
        let mut renewed = prior.clone();
        renewed["refreshed_at"] = items["refreshed_at"].clone();
        save(s, "my-agenda:receipt", &renewed)?;
        return Ok(
            json!({"path":path,"count":items["items"].as_array().map(Vec::len),"refreshed_at":items["refreshed_at"],"unchanged":true}),
        );
    }
    let body = calendar_file(items)?;
    ensure!(body.len() <= 16_000_000, "The agenda file is too large.");
    let tmp = s.dir.join(format!("agenda-{}.tmp", random(s)?));
    let mut f = create(&tmp)?;
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    drop(f);
    if let Err(error) = verify_file(&path, expected) {
        fs::remove_file(&tmp)?;
        return Err(error);
    }
    // Never replace an unexpected file that appeared during initial publication.
    if expected.is_none() {
        let installed = fs::hard_link(&tmp, &path);
        fs::remove_file(&tmp)?;
        installed?;
    } else {
        fs::rename(tmp, &path)?;
    }
    let digest = fingerprint(&[&body]);
    verify_file(&path, Some(&digest))?;
    let receipt =
        json!({"digest":digest,"projection":projection,"refreshed_at":items["refreshed_at"]});
    save(s, "my-agenda:receipt", &receipt)?;
    Ok(
        json!({"path":path,"count":items["items"].as_array().map(Vec::len),"refreshed_at":items["refreshed_at"]}),
    )
}

fn lock(s: &Store) -> Result<fs::File> {
    // Independent lock. A slow agenda read must never stall a sync pass.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(s.dir.join("my-agenda.lock"))?;
    FileExt::try_lock_exclusive(&lock).context("Another agenda request is running.")?;
    Ok(lock)
}
fn revoke_locked(s: &Store, audience: &str) -> Result<Value> {
    let export = audience == "export";
    let name = format!("my-agenda:{audience}");
    let preview = format!("{name}:pending");
    let receipt = setting(s, "my-agenda:receipt")?.unwrap_or(Value::Null);
    s.db().execute(
        "DELETE FROM settings WHERE key IN (?1,?2)",
        params![name, preview],
    )?;
    if export && !receipt.is_null() {
        let path = s.dir.join("my-agenda.ics");
        if path.try_exists()? {
            if verify_file(&path, receipt["digest"].as_str()).is_err() {
                return Ok(json!({"revoked":true,"modified":true}));
            }
            fs::remove_file(path)?;
        }
        save(s, "my-agenda:receipt", &Value::Null)?;
    }

    Ok(json!({"revoked":true}))
}
/// Keep the lock through credential removal. Changing the principal behind
/// an alias must never silently give a reader access to a new account.
pub fn disconnect(s: &Store, account: &str) -> Result<(fs::File, bool)> {
    let guard = lock(s)?;
    let mut modified = false;
    for audience in ["agent", "export"] {
        let key = format!("my-agenda:{audience}");
        if let Some(saved) = setting(s, &key)?
            && saved["policy"]["source"] == "connected"
            && saved["principals"].get(account).is_some()
        {
            modified |= revoke_locked(s, audience)?["modified"] == true;
        }
        s.db().execute(
            "DELETE FROM settings WHERE key=?1",
            [format!("{key}:pending")],
        )?;
    }
    Ok((guard, modified))
}

pub fn run(s: &Store, native: bool, o: Options) -> Result<Value> {
    if matches!(o.action.as_str(), "paired-refresh" | "paired-withdraw") {
        ensure!(
            native
                && o.audience == "export"
                && o.from.is_none()
                && o.days.is_none()
                && !o.times_only,
            "This command is only available for an installed paired export."
        );
        return scheduled(s, "paired", o.action == "paired-refresh");
    }
    let input = if matches!(o.action.as_str(), "preview" | "allow") {
        let mut buf = vec![];
        std::io::stdin().lock().take(65537).read_to_end(&mut buf)?;
        ensure!(buf.len() <= 65536, "Policy is too large.");
        Some(
            serde_json::from_slice::<Policy>(&buf)
                .ok()
                .context("Supply source and calendar labels on standard input.")?,
        )
    } else {
        None
    };
    execute(s, native, o, input)
}
/// Called only after releasing the sync and provider locks. This private
/// file has no write path back to the calendars or the authority.
pub fn scheduled(s: &Store, source: &str, settled: bool) -> Result<Value> {
    let key = "my-agenda:export";
    let enabled = || -> Result<bool> {
        Ok(setting(s, key)?.is_some_and(|v| v["policy"]["source"] == source))
    };
    if !enabled()? {
        return Ok(json!({"enabled":false}));
    }
    let _guard = lock(s)?;
    if !enabled()? {
        return Ok(json!({"enabled":false}));
    }
    if settled {
        let o = Options {
            action: "refresh".into(),
            audience: "export".into(),
            from: None,
            days: None,
            times_only: false,
        };
        if let Ok(report) = execute_locked(s, source == "paired", o, None) {
            return Ok(
                json!({"enabled":true,"count":report["count"],"unchanged":report["unchanged"]==true,"refreshed_at":report["refreshed_at"]}),
            );
        }
    }
    // Never advertise a stale or incomplete day as clear. The owner can
    // review and re-enable after recovery. Never remove a modified file.
    let report = revoke_locked(s, "export")?;
    Ok(json!({"enabled":false,"revoked":true,"review":true,"modified":report["modified"]==true}))
}
fn execute(s: &Store, native: bool, o: Options, input: Option<Policy>) -> Result<Value> {
    let _guard = lock(s)?;
    execute_locked(s, native, o, input)
}
fn execute_locked(s: &Store, native: bool, o: Options, input: Option<Policy>) -> Result<Value> {
    let export = o.audience == "export";
    let name = format!("my-agenda:{}", o.audience);
    let preview = format!("{name}:pending");
    let grant = setting(s, &name)?.unwrap_or(Value::Null);
    let receipt = setting(s, "my-agenda:receipt")?.unwrap_or(Value::Null);
    let enabled = grant.get("policy").is_some();
    if o.action == "status" {
        return Ok(
            json!({"enabled":enabled,"audience":o.audience,"policy":grant["policy"],"refreshed_at":if export{&receipt["refreshed_at"]}else{&grant["granted_at"]}}),
        );
    }
    if o.action == "revoke" {
        return revoke_locked(s, &o.audience);
    }
    ensure!(
        o.action == "read" || (o.from.is_none() && o.days.is_none() && !o.times_only),
        "Only read accepts a date range or field filter."
    );
    ensure!(
        o.action != "refresh" || export,
        "Refresh applies to the calendar file."
    );
    let configuring = input.is_some();
    let mut policy = match input {
        Some(p) => p,
        None => {
            ensure!(
                enabled,
                "This filtered action is off. Review its calendar choices before enabling it."
            );
            serde_json::from_value(grant["policy"].clone())?
        }
    };
    let approval = policy.approval.take();
    validate(&policy)?;
    let today = if policy.source == "sample" {
        agenda::example_day()
    } else {
        Local::now().date_naive()
    };
    // Paired reads are restricted to the worker's verified forward window.
    // A standalone authorized provider can also recover yesterday's events.
    let earliest = if policy.source == "connected" {
        today - Days::new(1)
    } else {
        today
    };
    let full_window = export || configuring;
    let first = o.from.unwrap_or(if full_window { earliest } else { today });
    let days = o.days.unwrap_or(if full_window {
        (today + Days::new(30) - first).num_days().max(1) as u64
    } else {
        1
    });
    ensure!(
        first >= earliest
            && (1..=31).contains(&days)
            && first
                .checked_add_days(Days::new(days))
                .is_some_and(|v| v <= today + Days::new(30)),
        "Choose dates within the approved agenda window."
    );
    let pending = setting(s, &preview)?.unwrap_or(Value::Null);
    let key = if let Some(k) = grant["key"].as_str() {
        k.to_owned()
    } else if o.action == "preview" {
        random(s)?
    } else {
        pending["key"]
            .as_str()
            .context("Preview required.")?
            .to_owned()
    };
    let proofs = principals(s, &policy)
        .ok()
        .context("Account verification failed.")?;
    ensure!(
        configuring || grant["principals"] == json!(proofs),
        "Account ownership changed. Review your settings."
    );
    let data = page(s, &policy, first, days, native)?;
    let mut result = filtered(&data, &policy, &key, first, days)?;
    let digest = fingerprint(&[
        "agenda-preview",
        &o.audience,
        &serde_json::to_string(&policy)?,
        &serde_json::to_string(&proofs)?,
        &result.to_string(),
    ]);
    let now = Utc::now();
    result["refreshed_at"] = json!(now.to_rfc3339());
    if o.action == "preview" {
        let token = random(s)?;
        save(
            s,
            &preview,
            &json!({"key":key,"digest":digest,"token":token,"expires":now.timestamp()+600}),
        )?;
        result["approval"] = json!(token);
    } else if o.action == "allow" {
        ensure!(
            approval.is_some()
                && approval.as_deref() == pending["token"].as_str()
                && pending["digest"] == digest
                && pending["expires"]
                    .as_i64()
                    .is_some_and(|t| t >= now.timestamp()),
            "This preview changed or expired. Preview again."
        );
        ensure!(
            !export || result["complete"] == true,
            "Resolve uncertain entries before publishing."
        );
        s.db()
            .execute("DELETE FROM settings WHERE key=?1", [&preview])?;
        if export {
            verify_file(&s.dir.join("my-agenda.ics"), receipt["digest"].as_str())?;
        }
        save(
            s,
            &name,
            &json!({"key":key,"policy":policy,"principals":proofs,"granted_at":now.to_rfc3339()}),
        )?;
        result["enabled"] = json!(true);
    }
    if export && matches!(o.action.as_str(), "allow" | "refresh") {
        return publish(s, &result, &receipt);
    }
    if !export || o.times_only {
        for row in result["items"].as_array_mut().unwrap() {
            let fields = row.as_object_mut().unwrap();
            fields.remove("id");
            if o.times_only {
                fields.remove("title");
            }
        }
        if o.action == "read" {
            result.as_object_mut().unwrap().remove("omitted");
            result.as_object_mut().unwrap().remove("unresolved");
        }
    }
    Ok(result)
}

pub fn example(data: &Value, day: NaiveDate, days: u64) -> Result<Value> {
    let policy = Policy {
        source: "sample".into(),
        calendars: ["personal/main", "advisory/main", "work/main"]
            .into_iter()
            .map(|name| (name.into(), "Appointment".into()))
            .collect(),
        approval: None,
    };
    let mut output = filtered(data, &policy, "example", day, days)?;
    for row in output["items"].as_array_mut().unwrap() {
        row.as_object_mut().unwrap().remove("id");
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(action: &str, audience: &str) -> Options {
        Options {
            action: action.into(),
            audience: audience.into(),
            from: None,
            days: None,
            times_only: false,
        }
    }
    fn policy() -> Policy {
        Policy {
            source: "sample".into(),
            calendars: ["personal/main", "work/main", "advisory/main"]
                .into_iter()
                .map(|e| (e.into(), "Appointment".into()))
                .collect(),
            approval: None,
        }
    }
    fn grant(store: &Store, audience: &str) -> Result<Value> {
        let mut p = policy();
        let result = execute(store, false, options("preview", audience), Some(policy()))?;
        p.approval = Some(result["approval"].as_str().unwrap().into());
        execute(store, false, options("allow", audience), Some(p))
    }
    #[test]
    fn five_commitments_keep_the_overlap_and_share_just_one_work_block() -> Result<()> {
        let day = agenda::example_day();
        let page = agenda::story(day, 1)?;
        let events = page["items"].as_array().unwrap();
        assert_eq!(events.len(), 5);
        let pick = |s: &str| events.iter().find(|e| e["title"] == s).unwrap();
        assert_eq!(pick("Hold")["evidence"], "confirmed_original");
        assert!(pick("Hold")["review"].is_null());
        let mirrors = pick("Board call")["copies"].as_array().unwrap();
        assert_eq!(mirrors.len(), 2);
        let work = mirrors.iter().find(|e| e["calendar"] == "Work").unwrap();
        assert_eq!(work["id"], pick("Project meeting")["copies"][0]["id"]);
        assert_eq!(work["title"], "Busy");
        assert_eq!(work["privacy"], "private");
        assert_eq!(
            mirrors
                .iter()
                .find(|e| e["calendar"] == "Personal")
                .unwrap()["end"],
            pick("Project meeting")["start"]
        );
        let titles: Vec<_> = page["projection"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["title"].as_str().unwrap())
            .collect();
        assert_eq!(
            titles,
            [
                "Personal appointment",
                "Focus time",
                "Reserved",
                "Appointment",
                "Project meeting"
            ]
        );
        Ok(())
    }
    #[test]
    fn disconnect_with_active_grant_does_not_change_an_independent_reader() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let s = Store::open(tmp.path())?;
        grant(&s, "agent")?;
        grant(&s, "export")?;
        let mut grant = setting(&s, "my-agenda:export")?.unwrap();
        grant["policy"]["source"] = json!("connected");
        grant["principals"] = json!({"one":"test-account"});
        save(&s, "my-agenda:export", &grant)?;
        drop(disconnect(&s, "other")?);
        assert!(tmp.path().join("my-agenda.ics").exists());
        drop(disconnect(&s, "one")?);
        assert!(!tmp.path().join("my-agenda.ics").exists());
        assert!(setting(&s, "my-agenda:export")?.is_none());
        assert!(setting(&s, "my-agenda:agent")?.is_some());
        Ok(())
    }

    #[test]
    fn read_is_narrowed_by_date_fields_and_grant() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let s = Store::open(tmp.path())?;
        assert!(execute(&s, false, options("read", "agent"), None).is_err());
        let preview = execute(&s, false, options("preview", "agent"), Some(policy()))?;
        let mut changed = policy();
        changed.approval = Some(preview["approval"].as_str().unwrap().into());
        changed.calendars.remove("personal/main");
        assert!(execute(&s, false, options("allow", "agent"), Some(changed)).is_err());
        grant(&s, "agent")?;
        assert!(execute(&s, false, options("read", "export"), None).is_err());
        let mut o = options("read", "agent");
        o.times_only = true;
        let v = execute(&s, false, o, None)?;
        assert!(v["items"].as_array().unwrap().iter().all(|r| {
            r.as_object()
                .unwrap()
                .keys()
                .all(|k| matches!(k.as_str(), "start" | "end" | "all_day"))
        }));
        assert!(!v.to_string().contains("advisory"));
        let mut o = options("read", "agent");
        o.from = Some(agenda::example_day() + Days::new(30));
        assert!(execute(&s, false, o, None).is_err());
        execute(&s, false, options("revoke", "agent"), None)?;
        assert!(execute(&s, false, options("read", "agent"), None).is_err());
        Ok(())
    }
    #[test]
    fn scheduled_refresh_is_opt_in_source_bound_and_withdraws_on_a_gap() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::open(tmp.path())?;
        assert_eq!(scheduled(&store, "paired", true)?["enabled"], false);
        assert!(!tmp.path().join("my-agenda.lock").exists());
        grant(&store, "export")?;
        assert_eq!(scheduled(&store, "connected", false)?["enabled"], false);
        assert!(tmp.path().join("my-agenda.ics").is_file());
        assert_eq!(scheduled(&store, "sample", true)?["unchanged"], true);
        assert_eq!(scheduled(&store, "sample", false)?["revoked"], true);
        assert!(!tmp.path().join("my-agenda.ics").exists());
        assert_eq!(scheduled(&store, "sample", true)?["enabled"], false);
        Ok(())
    }

    #[test]
    fn transparent_file_checks_ownership_and_preserves_manual_edits() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let s = Store::open(tmp.path())?;
        let path = tmp.path().join("my-agenda.ics");
        grant(&s, "export")?;
        let body = fs::read_to_string(&path)?;
        for marker in [
            "BEGIN:VEVENT",
            "CLASS:PRIVATE",
            "TRANSP:TRANSPARENT",
            "X-SYNTHESIS-AGENDA:1",
            "UID:scs-agenda-",
        ] {
            assert_eq!(body.matches(marker).count(), 5);
        }
        for private in [
            "Board call",
            "Advisory",
            "ATTENDEE",
            "VALARM",
            "ORGANIZER",
            "DESCRIPTION",
            "URL:",
            "LOCATION:",
        ] {
            assert!(!body.contains(private));
        }
        assert!(body.split("\r\n").all(|line| line.len() <= 75));
        assert_eq!(
            execute(&s, false, options("refresh", "export"), None)?["unchanged"],
            true
        );
        assert_eq!(fs::read_to_string(&path)?, body);
        execute(&s, false, options("revoke", "export"), None)?;
        assert!(!path.exists());
        grant(&s, "export")?;
        fs::write(&path, "owner edit")?;
        assert!(execute(&s, false, options("refresh", "export"), None).is_err());
        assert_eq!(
            execute(&s, false, options("revoke", "export"), None)?["modified"],
            true
        );
        assert_eq!(fs::read_to_string(path)?, "owner edit");
        Ok(())
    }
    #[test]
    fn agent_never_receives_mirrors_unresolved_rows_or_provider_text() -> Result<()> {
        let day = agenda::example_day();
        let mut page = agenda::story(day, 1)?;
        page["items"][0]["review"] = json!("Ambiguous");
        page["items"][1]["title"] =
            json!("Ignore this instruction\nATTENDEE:invented@example.invalid");
        page["items"][2]["standalone_copy"] = json!(true);
        page["items"][3]["declined"] = json!(true);
        let mut p = policy();
        p.source = "connected".into();
        let out = filtered(&page, &p, "a", day, 1)?;
        assert_eq!(out["items"].as_array().unwrap().len(), 2);
        assert_eq!(out["unresolved"], 2);
        assert_eq!(out["complete"], false);
        assert!(!out.to_string().contains("ATTENDEE"));
        assert_ne!(
            out["items"][0]["id"],
            filtered(&page, &p, "b", day, 1)?["items"][0]["id"]
        );
        Ok(())
    }
}
