//! Review is a view of the provider evidence that produced the agenda.
//! The only provider-affecting action is an explicit, version-bound decision
//! handed to the existing single writer. View preferences are never authority.
use super::{Agenda, Event, Page, needs_review};
use crate::client::{Job, Worker, words};
use crate::view::{self, field, list, muted};
use chrono::{DateTime, Utc};
use eframe::egui::{self, RichText, Ui};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;
#[path = "review_selection.rs"]
mod selection;
use selection::{decision_label, proposal, selectable, valid_selection, verified_all};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Review,
    Invitations,
    Activity,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Preference {
    action: String,
    target: String,
    until: i64,
    at: i64,
}

#[derive(Default)]
pub(super) struct Inbox {
    open: bool,
    paired: bool,
    sample: bool,
    section: Section,
    selected: String,
    query: String,
    rows: Vec<Value>,
    issues: Vec<String>,
    checked: String,
    verified: BTreeSet<String>,
    preview: Option<Value>,
    waiting: Option<Value>,
    notice: String,
    preferences: BTreeMap<String, Preference>,
    loaded: bool,
    visible_targets: BTreeSet<String>,
    submitted: bool,
    selection: BTreeSet<String>,
    bulk: Option<Value>,
    pending_checks: Vec<Value>,
    completed: Vec<Value>,
}

fn opaque(text: &str) -> String {
    digest(&SHA256, text.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn prefs_path() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(
        directories::ProjectDirs::from("org", "Synthesis Work", "Calendar Sync")?
            .data_local_dir()
            .join("view-v1.json"),
    )
}
fn fingerprint(v: &Value) -> String {
    opaque(
        &json!([
            v["id"],
            v["calendar"],
            v["start"],
            v["end"],
            v["revision"],
            v["title"],
            v["reason"]
        ])
        .to_string(),
    )
}
fn problem(event: &Event) -> bool {
    needs_review(&event.review) || event.standalone_copy
}
fn awaiting(event: &Event) -> bool {
    matches!(
        event.response.as_deref(),
        Some("needsAction" | "needs_action" | "NotResponded" | "notResponded")
    )
}
fn row_for(e: &Event) -> Value {
    json!({"id":e.id,"title":e.title,"calendar":e.calendar,"start":e.start,"end":e.end,
        "all_day":e.all_day,"revision":e.revision,"reason":e.review,"attending":e.response,
        "kind":if problem(e){"historical"}else{"event"},"evidence":e.evidence,
        "organizer":e.organizer,"busy":e.busy,"copies":e.copies.len()})
}
fn when(value: &Value) -> String {
    super::range_label(
        field(value, "start"),
        field(value, "end"),
        value["all_day"] == true,
    )
}
fn issue(status: &Value, rows: &[Value]) -> Option<&'static str> {
    if crate::health::paired(status).is_none() {
        for route in list(status, "routes")
            .iter()
            .filter(|v| v["enabled"] == true)
        {
            let report = &route["health"];
            match field(report, "state") {
                "blocked" | "coexistence" | "audience_changed" => {
                    return Some(
                        "A direction needs attention. Check account access, sharing and competing calendar rules in Sync health.",
                    );
                }
                "pending_readback" => {
                    return Some(
                        "The last save is awaiting provider confirmation. Check Sync health before retrying.",
                    );
                }
                "review_needed" => {
                    let review = &report["message"]["review"];
                    let total = review["ambiguous"].as_u64().unwrap_or(0)
                        + review["managed"].as_u64().unwrap_or(0);
                    let visible = rows
                        .iter()
                        .filter(|v| {
                            v["standalone"] == true
                                && v["decision"].is_null()
                                && list(v, "destinations")
                                    .iter()
                                    .any(|d| d["route"].is_string() && d["route"] == route["id"])
                        })
                        .count() as u64;
                    if total == 0 || visible < total {
                        return Some(
                            "The latest direction check includes cases beyond the visible decisions. Compare calendar directions and check the affected dates.",
                        );
                    }
                }
                _ => {}
            }
        }
    }
    let pair = crate::health::paired(status)?;
    let known = rows
        .iter()
        .filter(|r| r["kind"] != "historical" && r["decision"].is_null())
        .count() as u64;
    if pair["unresolved"].as_u64().is_some_and(|n| n > known) {
        return Some(
            "The scheduled report lists more decisions than the current calendar read. Refresh evidence and check the last successful run in Sync health.",
        );
    }
    match field(pair, "state") {
        "current"
            if pair["review"].as_u64().unwrap_or(0) == 0
                && pair["delayed"].as_u64().unwrap_or(0) == 0 =>
        {
            None
        }
        "review"
            if pair["unresolved"].as_u64().unwrap_or(0) > 0
                && pair["review"].as_u64().unwrap_or(0) == 0 =>
        {
            None
        }
        "stale" | "delayed" | "peer_delayed" | "report_delayed" | "incomplete" => Some(
            "Report delayed. Check the last successful times on both computers. The writer may still be running.",
        ),
        "pending" | "checking" => {
            Some("Checking whether a change was saved. Recheck the report before trying again.")
        }
        "settings_pending" => Some(
            "The two computers have different settings. Compare the proposed directions on both devices.",
        ),
        "paused" => Some("Protection is paused. Check your accounts before resuming."),
        "current" | "review" => {
            Some("A destination needs attention. Compare coverage before changing a block.")
        }
        _ => Some(
            "Coverage could not be confirmed. Check the last scheduled result and the affected account.",
        ),
    }
}

impl Inbox {
    fn remember(&mut self, row: &Value, action: &str, target: String, until: i64) {
        let key = fingerprint(row);
        if action == "undo" {
            self.preferences.remove(&key);
        } else {
            self.preferences.insert(
                key,
                Preference {
                    action: action.into(),
                    target,
                    until,
                    at: Utc::now().timestamp(),
                },
            );
        }
        if self.sample || cfg!(test) {
            return;
        }
        if self.save().is_err() {
            self.notice =
                "This view choice lasts only until you close the app. Check storage access.".into();
        }
    }
    // Only one-way version fingerprints and display preferences. No raw
    // event IDs, calendar names, titles, provider operations or permissions.
    fn save(&self) -> Result<(), ()> {
        let path = prefs_path().ok_or(())?;
        let dir = path.parent().ok_or(())?;
        std::fs::create_dir_all(dir).map_err(|_| ())?;
        if dir.canonicalize().map_err(|_| ())? != dir {
            return Err(());
        }
        let tmp = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            Utc::now().timestamp_micros()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).map_err(|_| ())?;
        serde_json::to_writer(&mut file, &self.preferences).map_err(|_| ())?;
        file.sync_all().map_err(|_| ())?;
        drop(file);
        std::fs::rename(tmp, path).map_err(|_| ())
    }
    fn pref(&self, row: &Value) -> Option<&Preference> {
        self.preferences.get(&fingerprint(row)).filter(|p| {
            (p.until == 0 || p.until > Utc::now().timestamp())
                && (p.action != "link" || self.visible_targets.contains(&p.target))
        })
    }
    pub(super) fn linked_count(&self, event: &Event) -> usize {
        let target = fingerprint(&row_for(event));
        self.rows
            .iter()
            .filter_map(|row| self.pref(row))
            .filter(|p| p.action == "link" && p.target == target)
            .count()
    }
    pub(super) fn visible(&self, id: &str) -> bool {
        !self
            .rows
            .iter()
            .find(|r| r["id"] == id && (r["kind"] == "historical" || r["decision"] == "copy"))
            .and_then(|r| self.pref(r))
            .is_some_and(|p| matches!(p.action.as_str(), "hide" | "link"))
    }
    pub(super) fn open(&mut self, id: &str) {
        self.open = true;
        self.section = Section::Review;
        self.selected = id.into();
        self.preview = None;
        self.bulk = None;
        self.query.clear();
    }
    pub(super) fn ingest(&mut self, page: &Page, paired: bool, sample: bool) {
        if self.sample != sample || self.paired != paired {
            *self = Self {
                sample,
                paired,
                ..Self::default()
            };
        }
        if !self.loaded && !sample {
            self.loaded = true;
            if let Some(path) = prefs_path()
                && path
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() < 4_194_304)
                && let Ok(data) = std::fs::read(path)
                && let Ok(p) = serde_json::from_slice(&data)
            {
                self.preferences = p;
            }
        }
        self.ingest_queue(&page.review_queue, &page.items);
    }
    fn ingest_queue(&mut self, queue: &Value, events: &[Event]) {
        self.checked = field(queue, "checked_at").into();
        self.verified = list(queue, "verified")
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        self.issues = list(queue, "errors")
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        self.visible_targets = events
            .iter()
            .filter(|e| !problem(e))
            .map(|e| fingerprint(&row_for(e)))
            .collect();
        let mut seen = BTreeSet::new();
        let mut rows: Vec<_> = list(queue, "items")
            .iter()
            .chain(list(queue, "history"))
            .cloned()
            .chain(events.iter().filter(|e| problem(e)).map(row_for))
            .filter(|r| !field(r, "id").is_empty() && seen.insert(field(r, "id").to_owned()))
            .collect();
        rows.sort_by_key(|r| (review_group(r).0, field(r, "start").to_owned()));
        if let Some(p) = &self.preview
            && !rows
                .iter()
                .any(|r| r["id"] == p["id"] && r["proofs"][field(p, "decision")] == p["proof"])
        {
            self.preview = None;
            self.notice = "Changed since review. Compare the latest times before deciding.".into();
        }
        if (!self.issues.is_empty() || !queue.is_object()) && !self.sample {
            for previous in &self.rows {
                if !seen.contains(field(previous, "id")) && previous["kind"] != "historical" {
                    let mut stale = previous.clone();
                    stale["proofs"] = Value::Null;
                    stale["blocked"] = json!(
                        "This is the last known result. Reconnect and refresh before deciding."
                    );
                    rows.push(stale);
                }
            }
        }
        if self
            .selection
            .iter()
            .any(|id| !rows.iter().any(|r| r["id"] == *id && selectable(r)))
            || self
                .bulk
                .as_ref()
                .is_some_and(|preview| !valid_selection(&rows, &self.selection, preview))
        {
            self.bulk = None;
            self.selection.clear();
            self.notice =
                "A selected case changed. Compare the latest evidence and choose the list again."
                    .into();
        }
        self.rows = rows;
    }
    fn answered(&self, r: &Value) -> bool {
        r["decision"].is_string() || self.pref(r).is_some()
    }
    fn needed(&self) -> usize {
        self.rows.iter().filter(|r| !self.answered(r)).count() + self.issues.len()
    }
    fn verify(&mut self, status: &Value) {
        if let Some(p) = self.waiting.take() {
            self.pending_checks.push(p);
        }
        let mut unfinished = Vec::new();
        for check in std::mem::take(&mut self.pending_checks) {
            self.waiting = Some(check.clone());
            self.verify_one(status);
            if let Some(p) = self.waiting.take() {
                unfinished.push(p);
            } else {
                self.completed.push(check);
            }
        }
        self.waiting = unfinished.pop();
        self.pending_checks = unfinished;
        if !self.pending_checks.is_empty() {
            self.notice = format!(
                "{} decisions awaiting current evidence. Check each calendar in Activity.",
                self.pending_checks.len() + 1
            );
        }
    }
    fn verify_one(&mut self, status: &Value) {
        let Some(p) = &self.waiting else { return };
        if !self.issues.is_empty() {
            return;
        }
        if p["standalone"] == true {
            if self.paired || self.sample {
                return;
            }
            let Some(at) = DateTime::parse_from_rfc3339(&self.checked).ok() else {
                return;
            };
            if at.timestamp() < p["submitted_at"].as_i64().unwrap_or(i64::MAX) {
                return;
            }
            if p["decision"] == "retire" {
                if verified_all(p, &self.verified) && !self.rows.iter().any(|r| r["id"] == p["id"])
                {
                    self.notice = "Removal verified. The surviving block is still busy.".into();
                    self.waiting = None;
                }
                return;
            }
            let Some(row) = self
                .rows
                .iter()
                .find(|r| r["standalone"] == true && r["id"] == p["id"] && r["case"] == p["case"])
            else {
                self.notice="This event changed or left the current dates. Review the latest calendar before deciding.".into();
                return;
            };
            let decision = field(p, "decision");
            if (decision == "undo" && row["decision"].is_null()) || row["decision"] == decision {
                if matches!(decision, "original" | "replace" | "restore")
                    && (row["gap_minutes"] != 0 || !row["blocked"].is_null())
                {
                    self.notice="Your decision is saved. Coverage is still pending. Check automatic sync in Settings.".into();
                    return;
                }
                self.notice = if matches!(decision, "original" | "replace" | "restore") {
                    "This time is covered on every reviewed destination."
                } else {
                    "Decision verified on the latest calendar read."
                }
                .into();
                self.waiting = None;
            }
            return;
        }
        let Some(pair) = crate::health::paired(status) else {
            return;
        };
        let Some(checked) = DateTime::parse_from_rfc3339(field(pair, "checked_at")).ok() else {
            return;
        };
        let Some(observed) = DateTime::parse_from_rfc3339(&self.checked).ok() else {
            return;
        };
        if checked.timestamp() <= p["submitted_at"].as_i64().unwrap_or(i64::MAX)
            || observed < checked
        {
            return;
        }
        let row = self.rows.iter().find(|r| r["id"] == p["id"]);
        let decision = field(p, "decision");
        let safe = pair["state"] == "current"
            && pair["healthy"] == pair["directions"]
            && pair["missing"] == 0
            && pair["duplicates"] == 0;
        let complete = match decision {
            "original" | "replace" => {
                safe && row.is_some_and(|r| {
                    r["decision"] == decision && r["gap_minutes"] == 0 && r["blocked"].is_null()
                })
            }
            "retire" => safe && row.is_none() && verified_all(p, &self.verified),
            "restore" => {
                safe && row.is_none()
                    && self.issues.is_empty()
                    && p["verify"].as_array().is_some_and(|v| {
                        !v.is_empty()
                            && v.iter().all(|token| {
                                token.as_str().is_some_and(|t| self.verified.contains(t))
                            })
                    })
            }
            "undo" => row.is_some_and(|r| r["decision"].is_null()),
            _ => row.is_some_and(|r| r["decision"] == decision),
        };
        if complete {
            self.notice = if decision == "retire" {
                "Removal verified. The surviving block is still busy."
            } else if matches!(decision, "original" | "restore" | "replace") {
                "Coverage verified on the latest calendar read."
            } else {
                "Decision verified on the latest calendar read."
            }
            .into();
            self.waiting = None;
        } else if row.is_none() && !matches!(decision, "restore" | "retire") {
            self.notice =
                "The event changed or left this window. Compare it again before acting.".into();
        }
    }
    fn send(ui: &Ui, worker: &mut Worker, action: &str, request: Option<Value>) {
        worker.start(
            ui.ctx(),
            Job::PairedReview(action.into()),
            "Checking the latest calendar evidence",
            words(&["paired-settings", action]),
            request.map(|v| Zeroizing::new(v.to_string())),
        );
    }
}

impl Agenda {
    pub fn open_review(&mut self) {
        self.review.open("");
    }

    pub fn review_header(&mut self, ui: &mut Ui, status: &Value, compact: bool) -> bool {
        if self.sample {
            return false;
        }
        self.review.verify(status);
        let mut clicked = false;
        let service = usize::from(
            issue(status, &self.review.rows).is_some() && self.review.issues.is_empty(),
        );
        let n = self.review.needed() + service + usize::from(self.error.is_some());
        let invites = self
            .page
            .items
            .iter()
            .flat_map(|e| std::iter::once(e).chain(&e.invitations))
            .filter(|e| awaiting(e))
            .count();
        let label = if n > 0 {
            format!("Review  {n}")
        } else {
            "Review".into()
        };
        if ui
            .selectable_label(
                self.review.open && self.review.section == Section::Review,
                RichText::new(label).color(if n > 0 {
                    ui.visuals().warn_fg_color
                } else {
                    view::PINE
                }),
            )
            .clicked()
        {
            self.review.open("");
            clicked = true;
        }
        if invites > 0
            && ui
                .button(if compact {
                    format!("RSVP {invites}")
                } else {
                    format!("Invitations  {invites}")
                })
                .clicked()
        {
            self.review.open("");
            self.review.section = Section::Invitations;
            clicked = true;
        }
        clicked
    }

    pub fn review_response(&mut self, action: &str, result: &Result<Value, String>) {
        if self.sample {
            return;
        }
        match (action, result) {
            ("review", Ok(reply)) => {
                self.review.notice = "Calendar evidence refreshed.".into();
                self.review.ingest_queue(reply, &self.page.items);
            }
            ("classify", Ok(reply)) => {
                self.review.submitted = false;
                self.review.preview = None;
                self.review.bulk = None;
                self.review.selection.clear();
                let answers = list(reply, "selected");
                let incoming = if answers.is_empty() {
                    std::slice::from_ref(reply)
                } else {
                    answers
                };
                if let Some(old) = self.review.waiting.take() {
                    self.review.pending_checks.push(old);
                }
                self.review
                    .pending_checks
                    .retain(|v| !incoming.iter().any(|a| a["id"] == v["id"]));
                for answer in incoming {
                    let mut saved = answer.clone();
                    if let Some(row) = self.review.rows.iter().find(|r| r["id"] == answer["id"]) {
                        for k in ["title", "calendar", "start", "end", "destinations"] {
                            saved[k] = row[k].clone();
                        }
                    }
                    self.review.pending_checks.push(saved);
                }
                self.review.waiting = self.review.pending_checks.pop();
                self.review.notice=if reply["standalone"]==true {"Decision saved. Checking the latest calendar evidence."} else {"Decision saved. Waiting for the primary’s scheduled check and a new calendar read."}.into();
            }
            ("classify" | "review", Err(_)) => {
                self.review.submitted = false;
                self.review.preview = None;
                self.review.bulk = None;
                self.review.selection.clear();
                self.review.notice =
                    "The full result is unconfirmed. Some selections may have been saved. Refresh and check Activity before deciding again.".into();
                for row in &mut self.review.rows {
                    row["proofs"] = Value::Null;
                }
            }
            _ => {}
        }
    }

    pub fn review_panel(
        &mut self,
        ctx: &egui::Context,
        worker: &mut Worker,
        status: &Value,
    ) -> Option<&'static str> {
        if !self.review.open {
            return None;
        }
        if !ctx.wants_keyboard_input() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.review.preview.take().is_none() && self.review.bulk.take().is_none() {
                self.review.open = false;
            }
            return None;
        }
        let mut target = None;
        let mut go = None;
        let offline = self.daily.offline || self.error.is_some() || !self.loaded;
        let invitations: Vec<_> = self
            .page
            .items
            .iter()
            .flat_map(|e| std::iter::once(e).chain(&e.invitations))
            .filter(|e| awaiting(e))
            .map(row_for)
            .collect();
        egui::SidePanel::right("calendar-review")
            .resizable(true).default_width(378.).min_width(300.)
            .frame(egui::Frame::new().fill(view::PAPER).inner_margin(egui::Margin::same(14)))
            .show(ctx,|ui|{
                ui.horizontal(|ui|{
                    ui.heading("Review");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                        if ui.button("Close").clicked(){self.review.open=false;}
                    });
                });
                ui.horizontal_wrapped(|ui|{
                    for (s,label) in [(Section::Review,"To review".to_string()),(Section::Invitations,format!("Invitations  {}",invitations.len())),(Section::Activity,"Activity".into())]{
                        if ui.selectable_label(self.review.section==s,label).clicked(){
                            self.review.section=s;self.review.bulk=None;
                            self.review.selected.clear();
                            self.review.preview=None;
                        }
                    }
                });
                let pending=worker.pending.keys().any(|j|matches!(j,Job::PairedReview(_)|Job::PairedSettings));
                let paired=self.paired&&!self.sample;
                ui.horizontal_wrapped(|ui|{
                    if paired&&ui.add_enabled(!pending&&!offline,egui::Button::new("Refresh evidence")).clicked(){
                        Inbox::send(ui,worker,"review",None);
                    }
                    if pending{ui.spinner();}
                    if let Ok(t)=DateTime::parse_from_rfc3339(&self.review.checked){
                        muted(ui,format!("Checked {}",t.with_timezone(&self.display_zone()).format("%b %-d · %-I:%M %p %Z")));
                    }
                });
                if offline{ui.label("Last known information. Read the calendars again before making a decision.");}
                if !self.review.notice.is_empty(){ui.colored_label(view::PINE,&self.review.notice);}
                if self.review.selected.is_empty(){
                    ui.add(egui::TextEdit::singleline(&mut self.review.query).hint_text("Find an event, date or calendar").desired_width(f32::INFINITY));
                }
                ui.separator();
                egui::ScrollArea::vertical().id_salt((&self.review.selected,self.review.section as u8)).show(ui,|ui|{
                    if !self.review.selected.is_empty(){
                        if ui.button("‹  All decisions").clicked(){self.review.selected.clear();self.review.preview=None;return}
                        let id=self.review.selected.clone();
                        let row=self.review.rows.iter().find(|r|r["id"]==id).cloned()
                            .or_else(||self.page.items.iter().find(|e|e.id==id).map(row_for));
                        if let Some(row)=row{
                            target=self.review.details(ui,worker,&row,&self.page.items,offline||pending);
                            if self.page.items.iter().any(|e|e.id==id) && ui.button("Show on calendar").clicked(){go=Some(id);}
                        }else{
                            ui.label("This occurrence is no longer in the current results. Check Activity and refresh before acting.");
                        }
                        return;
                    }
                    if self.review.section==Section::Review{
                        if self.review.select_panel(ui,worker,offline||pending) {return;}
                        let mut issues=self.review.issues.clone();
                        if let Some(msg)=issue(status,&self.review.rows)&&issues.is_empty(){issues.push(msg.into());}
                        if self.error.is_some(){issues.push("The latest agenda read failed. Check your account and connection.".into());}
                        if !issues.is_empty(){
                            ui.strong("Needs attention");
                            view::card().show(ui,|ui|{
                                for msg in &issues{ui.label(msg);}
                                if !self.sample{
                                    ui.horizontal_wrapped(|ui|{
                                        if ui.button("Sync health").clicked(){target=Some("health");}
                                        if ui.button("Accounts").clicked(){target=Some("accounts");}
                                        if ui.button("Check reports").clicked(){target=Some("status");}
                                    });
                                }
                            });
                        }
                    }
                    let query=self.review.query.trim().to_lowercase();
                    let section=self.review.section;
                    let mut shown=0;
                    let mut group=None;
                    let mut next=None;
                    let mut toggle=None;
                    let rows=if section==Section::Invitations{&invitations}else{&self.review.rows};
                    if section==Section::Activity{
                        for check in self.review.waiting.iter().chain(&self.review.pending_checks) {
                            ui.strong(format!("Waiting for verification · {}",action_label(field(check,"decision"))));
                            ui.label(format!("{} · {}",field(check,"calendar"),field(check,"title")));
                            if check["start"].is_string(){ui.label(when(check));}
                            if let Some(row)=self.review.rows.iter().find(|v|v["id"]==check["id"]) {
                                for dest in list(row,"destinations"){
                                    ui.label(format!("{} · {}",field(dest,"calendar"),if dest["minutes"]==0 && row["blocked"].is_null(){"Covered".to_string()}else{format!("{} min still unverified",dest["minutes"])}));
                                }
                            }
                        }
                        for done in self.review.completed.iter().rev().filter(|d|d["decision"]=="retire"||d["decision"]=="undo") {
                            muted(ui,format!("Verified · {} · {}",action_label(field(done,"decision")),field(done,"calendar")));
                        }
                    }
                    for row in rows{
                        let resolved=self.review.answered(row);
                        if (section==Section::Review&&resolved)||(section==Section::Activity&&!resolved){continue}
                        let title=field(row,"title");
                        let calendar=field(row,"calendar");
                        let when=when(row);
                        if !format!("{title} {calendar} {when} {}",field(row,"start")).to_lowercase().contains(&query){continue;}
                        let (order,heading)=review_group(row);
                        if section==Section::Review && group!=Some(order){
                            ui.add_space(6.);
                            ui.strong(heading);
                        }
                        group=Some(order);
                        shown+=1;
                        let event_id=field(row,"id");
                        ui.push_id(event_id,|ui|{
                            view::card().show(ui,|ui|{
                                ui.set_min_width(ui.available_width());
                                if section==Section::Review && !self.sample && selectable(row) {
                                    let mut picked=self.review.selection.contains(event_id);
                                    if ui.add_enabled(!offline&&!pending&&(picked||self.review.selection.len()<12),
                                        egui::Checkbox::new(&mut picked,"Select reservation")).changed() {
                                        toggle=Some((event_id.to_owned(),picked));
                                    }
                                }
                                if ui.button(RichText::new(title).strong().color(view::PINE)).clicked(){
                                    if section==Section::Invitations{go=Some(event_id.to_owned())}
                                    else{next=Some(event_id.to_owned());}
                                }
                                ui.label(&when);
                                muted(ui,calendar);
                                if section==Section::Activity{
                                    let state=self.review.pref(row).map_or_else(||field(row,"decision"),|p|p.action.as_str());
                                    ui.label(decision_label(row,state));
                                }else if let Some(n)=row["gap_minutes"].as_u64(){
                                    ui.label(format!("{} destinations · {n} uncovered min",list(row,"destinations").iter().filter(|d|d["minutes"].as_u64().is_some_and(|v|v>0)).count()));
                                }else if section==Section::Invitations{ui.label("Open to respond");}
                            });
                        });
                    }
                    if let Some((id,picked))=toggle {if picked {self.review.selection.insert(id);} else {self.review.selection.remove(&id);}}
                    if let Some(id)=next{self.review.open(&id);}
                    if shown==0 && !(section==Section::Activity && (self.review.waiting.is_some() || !self.review.completed.is_empty())){
                        muted(ui,if !query.is_empty(){"No matching entries."}else if section==Section::Invitations{"No unanswered invitations in the displayed dates."}else if section==Section::Activity{"No decisions in this window."}else if offline{"Waiting for a complete calendar read."}else{"No further decisions in the current results."});
                    }
                    if !self.sample&&!self.paired&&section==Section::Review&&ui.button("Compare calendar directions").clicked(){target=Some("migration");}
                });
            });
        if let Some(id) = go {
            self.show_event(&id);
            self.review.open = false;
        }
        if target.is_some_and(|s| s != "status") {
            self.review.open = false;
        }
        target
    }
}

fn review_group(row: &Value) -> (u8, &'static str) {
    match field(row, "kind") {
        "checking" | "duplicate" => (0, "Needs attention"),
        "historical" => (2, "Organize my view"),
        _ => (1, "Time at risk"),
    }
}

fn action_label(key: &str) -> &'static str {
    match key {
        "original" => "Protect my time",
        "copy" => "This is a copy",
        "local" => "Keep only here",
        "restore" => "Restore private Busy time",
        "independent" => "Keep the change independent",
        "replace" => "Protect uncovered time",
        "retire" => "Remove redundant Busy block",
        "suppress" => "Leave this time open",
        "undo" => "Undo this decision",
        "link" => "Linked in this view",
        "hide" => "Hidden from the main view",
        "later" => "Remind me later",
        "separate" => "Keep separate",
        _ => "Check decision",
    }
}

impl Inbox {
    fn details(
        &mut self,
        ui: &mut Ui,
        worker: &mut Worker,
        row: &Value,
        events: &[Event],
        locked: bool,
    ) -> Option<&'static str> {
        ui.add_space(8.);
        ui.heading(field(row, "title"));
        ui.label(when(row));
        muted(ui, field(row, "calendar"));
        let event = row["kind"] == "event";
        let historical = row["kind"] == "historical";
        let missing = row["kind"] == "missing";
        let changed = row["kind"] == "changed";
        let duplicate = row["kind"] == "duplicate";
        ui.add_space(8.);
        ui.strong(if row["kind"] == "checking" {
            "Why is this still pending?"
        } else if changed {
            "How should the changed block be handled?"
        } else if duplicate {
            "Which copy will stay?"
        } else if historical {
            "Is this a copy?"
        } else if event {
            "Why is this time busy?"
        } else if missing {
            "Does this time need protection?"
        } else {
            "Was this time set aside for you?"
        });
        if row["kind"] == "checking" {
            ui.label("The last observation is awaiting independent confirmation.");
            if ui.button("Check sync health").clicked() {
                return Some("health");
            }
        } else if changed {
            ui.label(
                "This block changed after it was saved. The app will never overwrite this edit.",
            );
            ui.label(format!("Saved · {}", when(row)));
            if let (Some(a), Some(b)) = (row["current_start"].as_str(), row["current_end"].as_str())
            {
                ui.label(format!("Current · {}", super::range_label(a, b, false)));
            }
            muted(
                ui,
                "Last editor unverified. A replacement uses a different block and only the remaining uncovered time.",
            );
        } else if duplicate {
            ui.label(format!(
                "Keep Busy {} · {} · {}",
                field(row, "survivor"),
                field(row, "survivor_calendar"),
                field(row, "survivor_title")
            ));
            ui.label(format!(
                "Second Busy {} · {} · {}",
                field(row, "candidate"),
                field(row, "source_calendar"),
                field(row, "source_title")
            ));
            if row["removal_verified"] == true && row["proofs"]["retire"].is_string() {
                ui.label("Both receipts and current versions match. The survivor covers this whole interval.");
            } else {
                ui.label("Keep both physical entries. Removal requires two current ownership records, matching originals and complete coverage.");
            }
        } else if event {
            ui.label(if row["busy"] == false {
                "This entry is marked free. It does not reserve this time."
            } else if row["busy"] == true {
                "This event marks time busy on its calendar."
            } else {
                "The calendar did not report its availability."
            });
            if let Some(n) = row["copies"].as_u64() {
                ui.label(format!("{n} linked calendar blocks"));
            }
        } else if historical {
            ui.label("No verified original is linked. Keeping this row separate protects the calendar entry from accidental changes.");
        } else if missing {
            ui.label("A saved Busy block is missing. No replacement will be made until the current source and coverage are checked.");
        } else {
            ui.label("The calendar does not establish whether this was reserved by a person or copied from elsewhere.");
        }
        if let Some(reason) = row["reason"].as_str() {
            muted(ui, reason);
        }
        for (key, title) in [
            ("source_title", "Original"),
            ("source_calendar", "Source"),
            ("creator", "Created by"),
            ("organizer", "Organizer"),
            ("changed", "Last changed"),
            ("attending", "Your response"),
            ("zone", "Source zone"),
        ] {
            if let Some(v) = row[key].as_str() {
                muted(ui, format!("{title} · {v}"));
            }
        }
        if row["recurring"] == true {
            ui.strong("Only this occurrence");
        }
        if let Some(reason) = row["blocked"].as_str() {
            ui.colored_label(ui.visuals().warn_fg_color, reason);
        }
        if let Some(d) = row["decision"].as_str() {
            ui.label(format!("Your choice · {}", decision_label(row, d)));
        }
        if let Some(n) = row["unique_minutes"].as_u64() {
            ui.label(format!(
                "{n} min at risk · {} min across destinations",
                row["gap_minutes"]
            ));
        }
        let selected = self.preview.as_ref().filter(|p| p["id"] == row["id"]);
        let decision = selected.map(|p| field(p, "decision")).unwrap_or("");
        for destination in list(row, "destinations") {
            view::card().show(ui,|ui|{
                ui.set_min_width(ui.available_width());
                ui.strong(field(destination,"calendar"));
                if destination["minutes"]==0{
                    ui.label("Already covered · no additional time needed");
                }else{
                    ui.label(format!("{} min open",destination["minutes"]));
                    for span in list(destination,"intervals"){
                        if let (Some(start),Some(end))=(span[0].as_str(),span[1].as_str()){
                            ui.label(super::range_label(start,end,false));
                        }
                    }
                    if matches!(decision,"original"|"restore"|"replace"){
                        ui.label("Add Busy only in the uncovered intervals. No guests, reminders or event details.");
                        match destination["creator"].as_str(){
                            Some(owner)=>{muted(ui,format!("Creator and organizer · {owner}"));},
                            None=>muted(ui,"Creator and organizer unverified"),
                        }
                        muted(ui,format!("Busy · {} · reader access unverified",field(destination,"visibility")));
                    }else if !decision.is_empty(){
                        ui.label("No new block for this decision. Independent commitments still apply.");
                    }
                }
            });
        }
        if let Some(preview) = selected.cloned() {
            ui.strong(decision_label(row, decision));
            if decision == "retire" {
                ui.label(format!("Remove Busy {} only. Keep Busy {} on {}. The original and its guests stay unchanged.",field(row,"candidate"),field(row,"survivor"),field(row,"calendar")));
                muted(
                    ui,
                    "Undo is available until removal. A completed removal requires a fresh coverage check.",
                );
            } else if decision == "undo" {
                ui.label("Withdraw this decision. Changes already made to a calendar need a fresh comparison.");
            }
            muted(
                ui,
                "Only this occurrence. Your primary computer checks it again before any calendar change. The original stays intact.",
            );
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !locked && !self.submitted,
                        egui::Button::new("Confirm decision"),
                    )
                    .clicked()
                {
                    self.submit(ui, worker, preview);
                }
                if ui.button("Back").clicked() {
                    self.preview = None;
                }
            });
            return None;
        }
        if (self.paired != (row["standalone"] == true)) && !self.sample && !event && !historical {
            ui.add_space(6.);
            ui.add_enabled_ui(!locked && !self.submitted, |ui| {
                for decision in [
                    "original",
                    "copy",
                    "local",
                    "restore",
                    "suppress",
                    "independent",
                    "replace",
                    "retire",
                    "undo",
                ] {
                    if let Some(preview) = proposal(row, decision)
                        && ui.button(decision_label(row, decision)).clicked()
                    {
                        self.preview = Some(preview);
                    }
                }
            });
            muted(
                ui,
                "Select an option to preview. No invitations will be sent.",
            );
        }
        if historical || row["decision"] == "copy" {
            ui.separator();
            ui.strong("Organize this view");
            muted(
                ui,
                "These choices change the display on this device only. Show copies reveals hidden entries.",
            );
            if let Some(p) = self.pref(row) {
                ui.label(action_label(&p.action));
                if ui.button("Undo view choice").clicked() {
                    self.remember(row, "undo", String::new(), 0);
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Keep separate").clicked() {
                        self.remember(row, "separate", String::new(), 0);
                    }
                    if ui.button("Hide from view").clicked() {
                        self.remember(row, "hide", String::new(), 0);
                    }
                });
                for candidate in events.iter().filter(|e| {
                    !problem(e)
                        && e.id != field(row, "id")
                        && e.calendar != field(row, "calendar")
                        && row["start"] == e.start
                        && row["end"] == e.end
                }) {
                    muted(
                        ui,
                        format!(
                            "{} · {} · {}",
                            candidate.calendar,
                            candidate.title,
                            when(&row_for(candidate))
                        ),
                    );
                    if ui
                        .button(format!(
                            "Link to {} · {}",
                            candidate.title, candidate.calendar
                        ))
                        .clicked()
                    {
                        self.remember(row, "link", fingerprint(&row_for(candidate)), 0);
                    }
                }
            }
            if !self.paired && !self.sample && ui.button("Compare with another calendar").clicked()
            {
                return Some("migration");
            }
        }
        if !event && !self.answered(row) {
            let now = Utc::now().timestamp();
            let until = DateTime::parse_from_rfc3339(field(row, "start"))
                .map_or(now + 3600, |t| (t.timestamp() - 900).min(now + 3600));
            if until > now && ui.button("Remind me in an hour or 15 min before").clicked() {
                self.remember(row, "later", String::new(), until);
                self.notice="Still visible on the calendar. Review will reopen automatically while the app is running.".into();
            }
        } else if self.pref(row).is_some_and(|p| p.action == "later")
            && ui.button("Reopen now").clicked()
        {
            self.remember(row, "undo", String::new(), 0);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;
    fn hold() -> Value {
        json!({"id":"id-1","title":"Hold","calendar":"Work","reason":"Unconfirmed","start":"2027-03-16T15:00:00Z",
        "end":"2027-03-16T15:30:00Z","gap_minutes":45,"unique_minutes":30,"issued":500,
        "proofs":{"original":"unique-authorization","local":"different-authorization"},
        "destinations":[{"calendar":"Personal","creator":"owner@example.invalid","visibility":"Private","minutes":15,"intervals":[["2027-03-16T15:15:00Z","2027-03-16T15:30:00Z"]]},
        {"calendar":"Family","creator":"another@example.invalid","visibility":"Private","minutes":30,"intervals":[["2027-03-16T15:00:00Z","2027-03-16T15:30:00Z"]]}]})
    }
    #[test]
    fn independent_review_uses_its_own_path_and_verifies_coverage() {
        let mut screen = Screen::new();
        let mut inbox = Inbox::default();
        let mut row = hold();
        row["standalone"] = json!(true);
        row["case"] = json!("v1");
        row["from"] = json!("2027-03-16");
        row["days"] = json!(1);
        inbox.ingest_queue(&json!({"items":[row.clone()]}), &[]);
        for button in [
            None,
            Some("Protect my time"),
            None,
            Some("Confirm decision"),
        ] {
            screen.frame(button, |ui, w| {
                inbox.details(ui, w, &row, &[], false);
            });
        }
        assert_eq!(screen.worker.last_args, Some(words(&["resolve"])));
        inbox.waiting = Some(
            json!({"standalone":true,"case":"v1","id":"id-1","submitted_at":1,"decision":"original"}),
        );
        row["decision"] = json!("original");
        for gap in [15, 0] {
            row["gap_minutes"] = json!(gap);
            inbox.ingest_queue(
                &json!({"items":[row],"checked_at":"2027-03-16T15:01:00Z"}),
                &[],
            );
            inbox.verify(&json!({}));
            assert_eq!(inbox.waiting.is_none(), gap == 0);
        }
    }
    #[test]
    fn from_event_to_recipient_bound_preview_and_confirmation() {
        let mut screen = Screen::new();
        let mut inbox = Inbox {
            paired: true,
            ..Default::default()
        };
        let row = hold();
        inbox.ingest_queue(&json!({"items":[row.clone(),row.clone()]}), &[]);
        assert_eq!(inbox.needed(), 1);
        inbox.open("id-1");
        screen.frame(None, |ui, w| {
            inbox.details(ui, w, &row, &[], false);
        });
        assert!(screen.has("30 min at risk"));
        assert!(screen.has("45 min across destinations"));
        assert!(!screen.has("Confirm decision"));
        screen.frame(Some("Protect my time"), |ui, w| {
            inbox.details(ui, w, &row, &[], false);
        });
        screen.frame(None, |ui, w| {
            inbox.details(ui, w, &row, &[], false);
        });
        assert!(screen.has("owner@example.invalid"));
        assert!(screen.has("another@example.invalid"));
        assert!(screen.has("No guests"));
        assert!(screen.worker.last_args.is_none());
        assert_eq!(
            inbox.preview.as_ref().unwrap()["proof"],
            "unique-authorization"
        );
        screen.frame(Some("Confirm decision"), |ui, w| {
            inbox.details(ui, w, &row, &[], false);
        });
        assert_eq!(
            screen.worker.last_args,
            Some(words(&["paired-settings", "classify"]))
        );
        assert!(inbox.preview.is_none());
    }
    #[test]
    fn changing_evidence_invalidates_confirmation_and_never_sends_from_sample() {
        let row = hold();
        let mut inbox = Inbox {
            sample: true,
            preview: Some(json!({"id":"id-1","proof":"old","decision":"original"})),
            ..Default::default()
        };
        inbox.ingest_queue(&json!({"items":[row.clone()]}), &[]);
        assert!(inbox.preview.is_none());
        let mut screen = Screen::new();
        screen.frame(None, |ui, w| {
            inbox.details(ui, w, &row, &[], false);
        });
        assert!(!screen.has("Protect my time"));
        assert!(screen.worker.last_args.is_none());
    }
    #[test]
    fn reversible_display_matching_never_authorizes_provider_work() {
        let mut owner = hold();
        owner["title"] = json!("Appointment");
        let original: Event = serde_json::from_value(owner).unwrap();
        let mut inbox = Inbox::default();
        let history = json!({"id":"id-2","kind":"historical","calendar":"Family","title":"Busy","reason":"Unlinked","start":original.start,"end":original.end});
        let second = json!({"id":"id-3","kind":"historical","calendar":"Personal","title":"Busy","reason":"Unlinked","start":original.start,"end":original.end});
        let queue = json!({"history":[history,second]});
        inbox.ingest_queue(&queue, std::slice::from_ref(&original));
        assert_eq!(inbox.needed(), 2);
        inbox.remember(&history, "link", fingerprint(&row_for(&original)), 0);
        inbox.remember(&second, "hide", String::new(), 0);
        assert!(!inbox.visible("id-2") && !inbox.visible("id-3"));
        assert_eq!((inbox.linked_count(&original), inbox.needed()), (1, 0));
        let prefs = serde_json::to_string(&inbox.preferences).unwrap();
        assert!(
            !prefs.contains("Appointment") && !prefs.contains("Family") && !prefs.contains("id-2")
        );
        inbox.remember(&second, "undo", String::new(), 0);
        inbox.ingest_queue(&queue, &[]);
        assert!(inbox.visible("id-2") && inbox.visible("id-3"));
        assert_eq!(inbox.needed(), 2);
        assert!(inbox.preview.is_none());
    }
    #[test]
    fn route_health_does_not_disappear_behind_a_different_route_or_failed_read() {
        let status = json!({"routes":[{"id":"target","enabled":true,"health":{"state":"review_needed","message":{"review":{"managed":1}}}}]});
        let mut row = hold();
        row["standalone"] = json!(true);
        row["destinations"][0]["route"] = json!("other");
        assert!(issue(&status, std::slice::from_ref(&row)).is_some());
        row["destinations"][0]["route"] = json!("target");
        assert!(issue(&status, std::slice::from_ref(&row)).is_none());
        let mut inbox = Inbox::default();
        inbox.ingest_queue(&json!({"items":[row]}), &[]);
        inbox.ingest_queue(&json!({"errors":["incomplete"],"items":[]}), &[]);
        assert_eq!(inbox.needed(), 2);
        assert!(inbox.rows[0]["proofs"].is_null());
    }

    #[test]
    fn no_verified_restoration_from_a_missing_case_or_old_report() {
        let mut inbox = Inbox {
            waiting: Some(
                json!({"id":"lost","decision":"restore","verify":["right-slot"],"submitted_at":100}),
            ),
            ..Default::default()
        };
        let status = json!({"local_workers":[{"kind":"paired","state":"current","healthy":7,"directions":7,"duplicates":0,"missing":0,"checked_at":"1970-01-01T00:03:00Z"}]});
        for (t, key) in [
            ("1970-01-01T00:02:00Z", "right-slot"),
            ("1970-01-01T00:04:00Z", "wrong-slot"),
        ] {
            inbox.ingest_queue(&json!({"verified":[key],"checked_at":t}), &[]);
            inbox.verify(&status);
            assert!(inbox.waiting.is_some());
        }
        inbox.ingest_queue(
            &json!({"verified":["right-slot"],"checked_at":"1970-01-01T00:04:00Z"}),
            &[],
        );
        inbox.verify(&status);
        assert!(inbox.waiting.is_none());
    }
}
